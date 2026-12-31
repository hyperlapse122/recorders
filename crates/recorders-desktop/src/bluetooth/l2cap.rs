//! The LE socket of Linux on the fixed channel that carries ATT.
#![allow(unsafe_code, reason = "std has no Bluetooth sockets")]

use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::Arc,
};

use recorders_core::{PlatformError, async_trait};
use tokio::{io::unix::AsyncFd, time::timeout};

use super::{CONTROL, att::AttChannel, bluez::Connect};
use crate::failed;

const ATT_CHANNEL: u16 = 4;
const PUBLIC: u8 = 1;
const RANDOM: u8 = 2;
/// The largest PDU that the client asks for.
const MTU: usize = 517;

pub(crate) struct L2cap;

#[async_trait]
impl Connect for L2cap {
    async fn connect(
        &self,
        local: [u8; 6],
        peer: [u8; 6],
        random: bool,
    ) -> Result<Arc<dyn AttChannel>, PlatformError> {
        let socket = Socket::open(local, peer, random).map_err(socket_error)?;
        // A connected socket is writable. SO_ERROR tells whether it connected.
        let writable = timeout(CONTROL, socket.0.writable())
            .await
            .map_err(|_| failed("the recorder did not answer in time"))?;
        drop(writable.map_err(socket_error)?);
        socket.take_error().map_err(socket_error)?;
        Ok(Arc::new(socket))
    }
}

/// `struct sockaddr_l2`.
#[repr(C)]
struct Address {
    family: libc::sa_family_t,
    psm: u16,
    address: [u8; 6],
    cid: u16,
    kind: u8,
}

impl Address {
    fn le(mut address: [u8; 6], kind: u8) -> Self {
        address.reverse();
        Self {
            family: libc::AF_BLUETOOTH as _,
            psm: 0,
            address,
            cid: ATT_CHANNEL.to_le(),
            kind,
        }
    }

    fn as_ptr(&self) -> *const libc::sockaddr {
        std::ptr::from_ref(self).cast()
    }
}

struct Socket(AsyncFd<OwnedFd>);

impl Socket {
    /// Starts to connect.
    fn open(local: [u8; 6], peer: [u8; 6], random: bool) -> io::Result<Self> {
        // SOCK_SEQPACKET keeps the boundaries between PDUs.
        // SAFETY: the call takes no pointers.
        let raw = unsafe {
            libc::socket(
                libc::AF_BLUETOOTH,
                libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: socket() returned a new descriptor that nothing else owns.
        let socket = unsafe { OwnedFd::from_raw_fd(raw) };
        let local = Address::le(local, PUBLIC);
        let peer = Address::le(peer, if random { RANDOM } else { PUBLIC });
        let length = size_of::<Address>() as libc::socklen_t;
        // SAFETY: the pointer refers to an initialized sockaddr_l2 of `length` bytes.
        if unsafe { libc::bind(raw, local.as_ptr(), length) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above.
        if unsafe { libc::connect(raw, peer.as_ptr(), length) } < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINPROGRESS) {
                return Err(error);
            }
        }
        // SAFETY: an OwnedFd stays open and keeps its number until it is dropped.
        Ok(Self(unsafe { AsyncFd::register(socket) }?))
    }

    fn take_error(&self) -> io::Result<()> {
        let mut error: libc::c_int = 0;
        let mut size = size_of_val(&error) as libc::socklen_t;
        // SAFETY: SO_ERROR writes an int to `error` and its size to `size`.
        let status = unsafe {
            libc::getsockopt(
                self.0.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                std::ptr::from_mut(&mut error).cast(),
                &mut size,
            )
        };
        match (status, error) {
            (0, 0) => Ok(()),
            (0, error) => Err(io::Error::from_raw_os_error(error)),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

#[async_trait]
impl AttChannel for Socket {
    async fn send(&self, pdu: &[u8]) -> Result<(), PlatformError> {
        loop {
            let mut ready = self.0.writable().await.map_err(socket_error)?;
            let sent = ready.try_io(|socket| {
                // SAFETY: the pointer refers to `pdu.len()` initialized bytes.
                let sent = unsafe {
                    libc::send(
                        socket.as_raw_fd(),
                        pdu.as_ptr().cast(),
                        pdu.len(),
                        libc::MSG_NOSIGNAL,
                    )
                };
                usize::try_from(sent).map_err(|_| io::Error::last_os_error())
            });
            match sent {
                Ok(Ok(sent)) if sent == pdu.len() => return Ok(()),
                Ok(Ok(_)) => return Err(failed("Linux sent only a part of a PDU")),
                Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => (),
                Ok(Err(error)) => return Err(socket_error(error)),
                Err(_) => (),
            }
        }
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        let mut buffer = [0; MTU];
        loop {
            let mut ready = self.0.readable().await.map_err(socket_error)?;
            let received = ready.try_io(|socket| {
                // MSG_TRUNC returns the real length of a PDU that does not fit.
                // SAFETY: the pointer refers to `buffer.len()` writable bytes.
                let received = unsafe {
                    libc::recv(
                        socket.as_raw_fd(),
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                        libc::MSG_TRUNC,
                    )
                };
                usize::try_from(received).map_err(|_| io::Error::last_os_error())
            });
            match received {
                Ok(Ok(0)) => return Err(PlatformError::Disconnected),
                Ok(Ok(length)) => {
                    return buffer
                        .get(..length)
                        .map(<[u8]>::to_vec)
                        .ok_or_else(|| failed("the recorder sent a PDU that is too long"));
                }
                Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => (),
                Ok(Err(error)) => return Err(socket_error(error)),
                Err(_) => (),
            }
        }
    }
}

fn socket_error(error: io::Error) -> PlatformError {
    match error.raw_os_error() {
        Some(libc::EACCES | libc::EPERM) => PlatformError::PermissionDenied {
            reason: error.to_string(),
        },
        Some(libc::ECONNRESET | libc::ENOTCONN | libc::ECONNABORTED | libc::EPIPE) => {
            PlatformError::Disconnected
        }
        _ => failed(error),
    }
}
