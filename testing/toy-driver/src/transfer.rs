use std::{
    io,
    net::{Ipv4Addr, SocketAddr, TcpStream},
    sync::Arc,
    time::Duration,
};

use async_io::Async;
use futures_lite::{AsyncReadExt, AsyncWriteExt};
use recorders_core::{
    Hotspot, HotspotAccess, Operation, Partial, RecorderError, Recording, Result,
};

use crate::session::{REPLY_LIMIT, ToySession, invalid};

const JOIN_LIMIT: Duration = Duration::from_secs(60);

fn network(error: io::Error) -> RecorderError {
    RecorderError::Platform {
        reason: error.to_string(),
    }
}

impl ToySession {
    pub(crate) async fn transfer(
        &mut self,
        recording: &Recording,
        partial: &mut Partial,
        operation: &Operation,
    ) -> Result<()> {
        let request = format!("GET {} {}", recording.id, partial.offset());
        let missing = partial.total() - partial.offset();
        if let Some(hotspot) = self
            .context
            .select_transport(operation, recording, missing, true, true)
            .await?
        {
            self.over_wifi(&request, partial, operation, hotspot).await
        } else {
            self.over_bluetooth(&request, partial, operation).await
        }
    }

    async fn over_bluetooth(
        &mut self,
        request: &str,
        partial: &mut Partial,
        operation: &Operation,
    ) -> Result<()> {
        operation.check()?;
        self.send(request).await?;
        let result = self.stream(partial, operation).await;
        if result.is_err() {
            // Read what is still on its way, so the next command gets its own reply.
            let rest = operation.wind_down();
            self.send("STOP").await?;
            while self.frame(&rest).await? != b"STOPPED" {}
        }
        result
    }

    async fn stream(&mut self, partial: &mut Partial, operation: &Operation) -> Result<()> {
        while !partial.is_complete() {
            let frame = self.frame(operation).await?;
            let (position, data) = frame
                .strip_prefix(b"DATA ")
                .and_then(|frame| frame.split_first_chunk::<4>())
                .ok_or_else(|| invalid("unexpected data"))?;
            partial.write(u32::from_le_bytes(*position).into(), data)?;
        }
        Ok(())
    }

    async fn over_wifi(
        &mut self,
        request: &str,
        partial: &mut Partial,
        operation: &Operation,
        hotspot: Arc<dyn Hotspot>,
    ) -> Result<()> {
        operation.check()?;
        let command = operation.wind_down();
        let access = self.ask(&command, "WIFI", "ACCESS").await?;
        let result = self
            .over_tcp(&access, request, partial, operation, hotspot)
            .await;
        // The recorder dropped Bluetooth. Get it back, whatever happened.
        self.context.leave().await;
        self.reopen(&command).await?;
        // A silent socket says nothing about the Bluetooth session.
        result.map_err(|error| match error {
            RecorderError::NoReply => network(io::ErrorKind::TimedOut.into()),
            error => error,
        })
    }

    async fn over_tcp(
        &self,
        access: &str,
        request: &str,
        partial: &mut Partial,
        operation: &Operation,
        hotspot: Arc<dyn Hotspot>,
    ) -> Result<()> {
        let fields: Vec<_> = access.split(' ').collect();
        let [ssid, password, port] = fields.as_slice() else {
            return Err(invalid("malformed access point"));
        };
        let port = port.parse().map_err(|_| invalid("malformed port"))?;
        self.context
            .join_with(
                operation,
                hotspot,
                HotspotAccess::new(*ssid, *password),
                JOIN_LIMIT,
            )
            .await?;
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let connect = async {
            let mut socket = Async::<TcpStream>::connect(address).await?;
            socket.write_all(format!("{request}\n").as_bytes()).await?;
            Ok(socket)
        };
        let mut socket = self
            .context
            .limited(operation, REPLY_LIMIT, async {
                connect.await.map_err(network)
            })
            .await?;
        let mut buffer = [0; 4096];
        while !partial.is_complete() {
            let read = async { socket.read(&mut buffer).await.map_err(network) };
            let read = self.context.limited(operation, REPLY_LIMIT, read).await?;
            if read == 0 {
                return Err(network(io::ErrorKind::UnexpectedEof.into()));
            }
            partial.write(partial.offset(), &buffer[..read])?;
        }
        Ok(())
    }
}
