//! Ping Minecraft servers.

use std::io;

use azalea_protocol::{
    address::{ResolvableAddr, ServerAddr},
    connect::{Connection, ConnectionError, Proxy},
    packets::{
        ClientIntention, PROTOCOL_VERSION,
        handshake::{
            ClientboundHandshakePacket, ServerboundHandshakePacket,
            s_intention::ServerboundIntention,
        },
        status::{
            ClientboundStatusPacket, c_status_response::ClientboundStatusResponse,
            s_status_request::ServerboundStatusRequest,
        },
    },
    resolve,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PingError {
    #[error("{0}")]
    Resolve(#[from] resolve::ResolveError),
    #[error("{0}")]
    Connection(#[from] ConnectionError),
    #[error("{0}")]
    ReadPacket(#[from] Box<azalea_protocol::read::ReadPacketError>),
    #[error("{0}")]
    WritePacket(#[from] io::Error),
    #[error("The given address could not be parsed into a ServerAddress")]
    InvalidAddress,
}

/// Ping a Minecraft server.
///
/// # Examples
///
/// ```rust,no_run
/// use azalea_client::ping;
///
/// #[tokio::main]
/// async fn main() {
///     let response = ping::ping_server("play.hypixel.net").await.unwrap();
///     println!("{}", response.description.to_ansi());
/// }
/// ```
pub async fn ping_server(
    address: impl ResolvableAddr,
) -> Result<ClientboundStatusResponse, PingError> {
    let address = address.resolve().await?;
    let conn = Connection::new(&address.socket).await?;
    ping_server_with_connection(address.server, conn).await
}

/// Ping a Minecraft server through a SOCKS5 proxy.
pub async fn ping_server_with_proxy(
    address: impl ResolvableAddr,
    proxy: Proxy,
) -> Result<ClientboundStatusResponse, PingError> {
    let address = address.resolve().await?;
    let conn = Connection::new_with_proxy(&address.socket, proxy).await?;
    ping_server_with_connection(address.server, conn).await
}

/// Ping a Minecraft server after we've already created a [`Connection`].
///
/// The `Connection` must still be in the handshake state (which is the state
/// it's in immediately after it's created).
pub async fn ping_server_with_connection(
    address: ServerAddr,
    mut conn: Connection<ClientboundHandshakePacket, ServerboundHandshakePacket>,
) -> Result<ClientboundStatusResponse, PingError> {
    // send the client intention packet and switch to the status state
    conn.write(ServerboundIntention {
        protocol_version: PROTOCOL_VERSION,
        hostname: address.host.clone(),
        port: address.port,
        intention: ClientIntention::Status,
    })
    .await?;
    let mut conn = conn.status();

    // send the empty status request packet
    conn.write(ServerboundStatusRequest {}).await?;

    // Each iteration reads a new packet. Matching again on one packet read
    // before the loop would spin forever on a stray pong.
    loop {
        match conn.read().await? {
            ClientboundStatusPacket::StatusResponse(p) => return Ok(p),
            ClientboundStatusPacket::PongResponse(_) => {
                // we should never get this packet since we didn't send a ping
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Cursor, sync::mpsc, time::Duration};

    use azalea_buf::AzBuf;
    use azalea_protocol::packets::{
        handshake::ServerboundHandshakePacket,
        status::{ServerboundStatusPacket, c_pong_response::ClientboundPongResponse},
    };
    use tokio::net::TcpListener;

    use super::*;

    const STATUS_JSON: &str = r#"{"description":"hi","players":{"max":20,"online":3},"version":{"name":"1.21.4","protocol":769}}"#;

    /// A server that answers the status request with a pong first. The ping
    /// used to match on that one packet forever (a busy loop that never read
    /// the response).
    #[test]
    fn a_stray_pong_before_the_response_is_skipped() {
        let (done_tx, done_rx) = mpsc::channel();
        // on its own thread: a regression spins without yielding, which a
        // timeout on the same runtime could not interrupt
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let res = rt.block_on(async {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let server = tokio::spawn(async move {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut conn: Connection<
                        ServerboundHandshakePacket,
                        ClientboundHandshakePacket,
                    > = Connection::wrap(stream);
                    let ServerboundHandshakePacket::Intention(intention) =
                        conn.read().await.unwrap();
                    assert_eq!(intention.intention, ClientIntention::Status);
                    let mut conn = conn.status();
                    let ServerboundStatusPacket::StatusRequest(_) = conn.read().await.unwrap()
                    else {
                        panic!("want a status request");
                    };
                    conn.write(ClientboundPongResponse { time: 1 })
                        .await
                        .unwrap();
                    // the packet's body is the JSON as one string
                    let mut body = Vec::new();
                    STATUS_JSON.to_owned().azalea_write(&mut body).unwrap();
                    let response =
                        ClientboundStatusResponse::azalea_read(&mut Cursor::new(&body)).unwrap();
                    conn.write(response).await.unwrap();
                    // keep the socket open until the client has read both
                    tokio::time::sleep(Duration::from_secs(5)).await;
                });
                let conn = Connection::new(&addr).await.unwrap();
                let res = ping_server_with_connection(
                    ServerAddr {
                        host: "localhost".into(),
                        port: addr.port(),
                    },
                    conn,
                )
                .await;
                server.abort();
                res
            });
            let _ = done_tx.send(res);
        });
        let response = done_rx
            .recv_timeout(Duration::from_secs(20))
            .expect("the ping never returned (it spins on the pong)")
            .expect("the ping failed");
        assert_eq!(response.description.to_string(), "hi");
    }
}
