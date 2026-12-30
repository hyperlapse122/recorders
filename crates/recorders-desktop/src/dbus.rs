//! What BlueZ and NetworkManager have in common.

use std::{collections::HashMap, time::Duration};

use recorders_core::{PlatformError, async_trait};
use zbus::{Connection, OwnedVariant, Variant, connection::Builder, fdo};

use crate::failed;

const METHOD_LIMIT: Duration = Duration::from_secs(5);

/// Opens a connection to the bus. The daemons end what a client started when
/// its connection closes, so each task has its own.
#[async_trait]
pub(crate) trait Bus: Send + Sync + 'static {
    async fn connect(&self) -> zbus::Result<Connection>;
}

#[cfg(target_os = "linux")]
#[derive(Default)]
pub(crate) struct SystemBus;

#[cfg(target_os = "linux")]
#[async_trait]
impl Bus for SystemBus {
    async fn connect(&self) -> zbus::Result<Connection> {
        limit(Builder::system()).build().await
    }
}

pub(crate) fn limit(builder: Builder<'_>) -> Builder<'_> {
    builder.method_timeout(METHOD_LIMIT)
}

pub(crate) fn bus_error(error: zbus::Error) -> PlatformError {
    let denied = match &error {
        zbus::Error::FDO(error) => matches!(
            **error,
            fdo::Error::AccessDenied(_) | fdo::Error::AuthFailed(_)
        ),
        zbus::Error::MethodError(name, ..) => matches!(
            name.as_str().rsplit('.').next(),
            Some("PermissionDenied" | "AccessDenied" | "NotAuthorized")
        ),
        _ => false,
    };
    if denied {
        PlatformError::PermissionDenied {
            reason: error.to_string(),
        }
    } else {
        failed(error)
    }
}

/// Whether the object of a call does not exist.
pub(crate) fn missing(error: &zbus::Error) -> bool {
    match error {
        zbus::Error::FDO(error) => matches!(**error, fdo::Error::UnknownObject(_)),
        zbus::Error::MethodError(name, ..) => matches!(
            name.as_str().rsplit('.').next(),
            Some("InvalidConnection" | "UnknownConnection" | "UnknownObject")
        ),
        _ => false,
    }
}

pub(crate) fn property<T: TryFrom<Variant<'static>>>(
    properties: &HashMap<String, OwnedVariant>,
    name: &str,
) -> Option<T> {
    T::try_from(properties.get(name)?.clone().into()).ok()
}

/// Two ends of a connection without a bus, for a simulated daemon.
#[cfg(test)]
pub(crate) async fn pair(
    serve: impl FnOnce(Builder<'static>) -> Builder<'static>,
) -> zbus::Result<(Connection, Connection)> {
    let (client, server) = std::os::unix::net::UnixStream::pair()?;
    let client = limit(Builder::unix_stream(client)).p2p();
    let server = serve(
        Builder::unix_stream(server)
            .server(zbus::Guid::generate())
            .p2p(),
    );
    futures_lite::future::try_zip(client.build(), server.build()).await
}
