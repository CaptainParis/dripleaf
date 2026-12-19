//! Connect to remote servers/clients.

use std::{
    fmt::{self, Debug, Display},
    io::{self, Cursor},
    marker::PhantomData,
    net::SocketAddr,
    sync::Arc,
};

#[cfg(feature = "online-mode")]
use azalea_auth::{
    game_profile::GameProfile,
    sessionserver::{ClientSessionServerError, ServerSessionServerError},
};
use azalea_crypto::{Aes128CfbDec, Aes128CfbEnc};
use thiserror::Error;
use tokio::{
    io::{AsyncWriteExt, BufStream},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf, ReuniteError},
    },
};
use tracing::{error, info};
#[cfg(feature = "online-mode")]
use uuid::Uuid;

#[cfg(feature = "online-mode")]
use crate::packets::login::ClientboundHello;
use crate::{
    packets::{
        ProtocolPacket,
        config::{ClientboundConfigPacket, ServerboundConfigPacket},
        game::{ClientboundGamePacket, ServerboundGamePacket},
        handshake::{ClientboundHandshakePacket, ServerboundHandshakePacket},
        login::{ClientboundLoginPacket, ServerboundLoginPacket},
        status::{ClientboundStatusPacket, ServerboundStatusPacket},
    },
    read::{ReadPacketError, deserialize_packet, read_raw_packet, try_read_raw_packet},
    write::{serialize_packet, write_raw_packet, write_raw_packets},
};

pub struct RawReadConnection {
    pub read_stream: OwnedReadHalf,
    pub buffer: Cursor<Vec<u8>>,
    pub compression_threshold: Option<u32>,
    pub dec_cipher: Option<Aes128CfbDec>,
    /// An owned duplicate of the connection's socket, taken before the
    /// stream was split (client connections only).
    ///
    /// Shutting it down closes the connection for both halves from any
    /// thread, even one that can't reach the halves (a watchdog closing the
    /// connection of a stuck bot). It's its own file descriptor, so it can
    /// never refer to another connection's socket after this one is closed.
    pub socket: Option<Arc<socket2::Socket>>,
}

pub struct RawWriteConnection {
    pub write_stream: OwnedWriteHalf,
    pub compression_threshold: Option<u32>,
    pub enc_cipher: Option<Aes128CfbEnc>,
}

/// The read half of a connection.
pub struct ReadConnection<R: ProtocolPacket> {
    pub raw: RawReadConnection,
    _reading: PhantomData<R>,
}

/// The write half of a connection.
pub struct WriteConnection<W: ProtocolPacket> {
    pub raw: RawWriteConnection,
    _writing: PhantomData<W>,
}

/// A connection that can read and write packets.
///
/// # Examples
///
/// Join an offline-mode server and go through the handshake.
/// ```rust,no_run
/// use azalea_protocol::{
///     connect::Connection,
///     packets::{
///         self, ClientIntention, PROTOCOL_VERSION,
///         handshake::ServerboundIntention,
///         login::{ClientboundLoginPacket, ServerboundHello, ServerboundKey},
///     },
///     resolver,
/// };
///
/// #[tokio::main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     let resolved_address = resolver::resolve_address(&"localhost".try_into().unwrap()).await?;
///     let mut conn = Connection::new(&resolved_address).await?;
///
///     // handshake
///     conn.write(ServerboundIntention {
///         protocol_version: PROTOCOL_VERSION,
///         hostname: resolved_address.ip().to_string(),
///         port: resolved_address.port(),
///         intention: ClientIntention::Login,
///     })
///     .await?;
///
///     let mut conn = conn.login();
///
///     // login
///     conn.write(ServerboundHello {
///         name: "bot".to_owned(),
///         profile_id: uuid::Uuid::nil(),
///     })
///     .await?;
///
///     let (conn, game_profile) = loop {
///         let packet = conn.read().await?;
///         match packet {
///             ClientboundLoginPacket::Hello(p) => {
///                 let e = azalea_crypto::encrypt(&p.public_key, &p.challenge).unwrap();
///
///                 conn.write(ServerboundKey {
///                     key_bytes: e.encrypted_public_key,
///                     encrypted_challenge: e.encrypted_challenge,
///                 })
///                 .await?;
///                 conn.set_encryption_key(e.secret_key);
///             }
///             ClientboundLoginPacket::LoginCompression(p) => {
///                 conn.set_compression_threshold(p.compression_threshold);
///             }
///             ClientboundLoginPacket::LoginFinished(p) => {
///                 break (conn.config(), p.game_profile);
///             }
///             ClientboundLoginPacket::LoginDisconnect(p) => {
///                 eprintln!("login disconnect: {}", p.reason);
///                 return Err("login disconnect".into());
///             }
///             ClientboundLoginPacket::CustomQuery(p) => {}
///             ClientboundLoginPacket::CookieRequest(p) => {
///                 conn.write(packets::login::ServerboundCookieResponse {
///                     key: p.key,
///                     payload: None,
///                 })
///                 .await?;
///             }
///         }
///     };
///
///     Ok(())
/// }
/// ```
pub struct Connection<R: ProtocolPacket, W: ProtocolPacket> {
    pub reader: ReadConnection<R>,
    pub writer: WriteConnection<W>,
}

impl RawReadConnection {
    /// Start decrypting what's read with `cipher`.
    ///
    /// Bytes that were already read from the socket but not yet split into a
    /// packet are decrypted too: the other side sent them after it switched
    /// encryption on, they only reached us before the cipher did (in the
    /// same TCP segment as the packet before them, for example). Left as
    /// they are, they'd be parsed as plaintext.
    ///
    /// If a cipher was already set, the buffered bytes were decrypted with it
    /// and are left alone.
    pub fn set_cipher(&mut self, mut cipher: Aes128CfbDec) {
        if self.dec_cipher.is_none() {
            let start = (self.buffer.position() as usize).min(self.buffer.get_ref().len());
            // network-safe: start is at most the length (min above)
            let unread = &mut self.buffer.get_mut()[start..];
            if !unread.is_empty() {
                azalea_crypto::decrypt_packet(&mut cipher, unread);
            }
        }
        self.dec_cipher = Some(cipher);
    }

    pub async fn read(&mut self) -> Result<Box<[u8]>, Box<ReadPacketError>> {
        read_raw_packet::<_>(
            &mut self.read_stream,
            &mut self.buffer,
            self.compression_threshold,
            &mut self.dec_cipher,
        )
        .await
    }

    pub fn try_read(&mut self) -> Result<Option<Box<[u8]>>, Box<ReadPacketError>> {
        try_read_raw_packet::<_>(
            &mut self.read_stream,
            &mut self.buffer,
            self.compression_threshold,
            &mut self.dec_cipher,
        )
    }
}

impl RawWriteConnection {
    async fn finish_write(&mut self, result: io::Result<()>) -> io::Result<()> {
        // detect broken pipe
        if let Err(e) = &result
            && e.kind() == io::ErrorKind::BrokenPipe
        {
            info!("Broken pipe, shutting down connection.");
            if let Err(e) = self.shutdown().await {
                error!("Couldn't shut down: {}", e);
            }
        }
        result
    }

    pub async fn write(&mut self, packet: &[u8]) -> io::Result<()> {
        let result = write_raw_packet(
            packet,
            &mut self.write_stream,
            self.compression_threshold,
            &mut self.enc_cipher,
        )
        .await;
        self.finish_write(result).await
    }

    pub async fn write_batch(&mut self, packets: impl Iterator<Item = &[u8]>) -> io::Result<()> {
        let result = write_raw_packets(
            packets,
            &mut self.write_stream,
            self.compression_threshold,
            &mut self.enc_cipher,
        )
        .await;
        self.finish_write(result).await
    }

    /// End the connection.
    pub async fn shutdown(&mut self) -> io::Result<()> {
        self.write_stream.shutdown().await
    }
}

impl<R> ReadConnection<R>
where
    R: ProtocolPacket + Debug,
{
    /// Read a packet from the stream.
    pub async fn read(&mut self) -> Result<R, Box<ReadPacketError>> {
        let raw_packet = self.raw.read().await?;
        deserialize_packet(&mut Cursor::new(&raw_packet))
    }

    /// Try to read a packet from the stream, or return Ok(None) if there's no
    /// packet.
    pub fn try_read(&mut self) -> Result<Option<R>, Box<ReadPacketError>> {
        let Some(raw_packet) = self.raw.try_read()? else {
            return Ok(None);
        };
        Ok(Some(deserialize_packet(&mut Cursor::new(&raw_packet))?))
    }
}
impl<W> WriteConnection<W>
where
    W: ProtocolPacket + Debug,
{
    /// Write a packet to the server.
    pub async fn write(&mut self, packet: W) -> io::Result<()> {
        // a packet can fail to encode (too big, a string over its limit),
        // and its contents can come from the server, so that's an error
        let raw = serialize_packet(&packet).map_err(io::Error::other)?;
        self.raw.write(&raw).await
    }

    /// Write a batch of packets to the server
    pub async fn write_batch(&mut self, packets: &[W]) -> io::Result<()> {
        let serialized_packets: Vec<Box<[u8]>> = packets
            .iter()
            .map(|packet| serialize_packet(packet).map_err(io::Error::other))
            .collect::<io::Result<_>>()?;
        self.raw
            .write_batch(serialized_packets.iter().map(|data| data.as_ref()))
            .await
    }

    /// End the connection.
    pub async fn shutdown(&mut self) -> io::Result<()> {
        self.raw.shutdown().await
    }
}

impl<R, W> Connection<R, W>
where
    R: ProtocolPacket + Debug,
    W: ProtocolPacket + Debug,
{
    /// Read a packet from the other side of the connection.
    pub async fn read(&mut self) -> Result<R, Box<ReadPacketError>> {
        self.reader.read().await
    }

    /// Try to read a packet from the other side of the connection, or return
    /// Ok(None) if there's no packet to read.
    pub fn try_read(&mut self) -> Result<Option<R>, Box<ReadPacketError>> {
        self.reader.try_read()
    }

    /// Set our compression threshold, i.e. the maximum size that a packet is
    /// allowed to be without getting compressed.
    ///
    /// Setting it to 0 means every packet will be compressed. If you set it to
    /// less than 0 then compression is disabled.
    pub fn set_compression_threshold(&mut self, threshold: i32) {
        if threshold >= 0 {
            self.reader.raw.compression_threshold = Some(threshold as u32);
            self.writer.raw.compression_threshold = Some(threshold as u32);
        } else {
            self.reader.raw.compression_threshold = None;
            self.writer.raw.compression_threshold = None;
        }
    }

    /// Set the encryption key that is used to encrypt and decrypt packets.
    ///
    /// It's the same for both reading and writing. Bytes that were read
    /// from the socket before this call but not yet returned as a packet are
    /// decrypted as well (see [`RawReadConnection::set_cipher`]).
    pub fn set_encryption_key(&mut self, key: [u8; 16]) {
        let (enc_cipher, dec_cipher) = azalea_crypto::create_cipher(&key);
        self.reader.raw.set_cipher(dec_cipher);
        self.writer.raw.enc_cipher = Some(enc_cipher);
    }

    /// Write a packet to the other side of the connection.
    pub async fn write(&mut self, packet: impl crate::packets::Packet<W>) -> io::Result<()> {
        let packet = packet.into_variant();
        self.writer.write(packet).await
    }

    /// Write a batch of packets to the other side of the connection.
    pub async fn write_batch(&mut self, packets: &[W]) -> io::Result<()> {
        self.writer.write_batch(packets).await
    }

    /// Split the reader and writer into two objects.
    ///
    /// This doesn't allocate.
    #[must_use]
    pub fn into_split(self) -> (ReadConnection<R>, WriteConnection<W>) {
        (self.reader, self.writer)
    }

    /// Split the reader and writer into the state-agnostic
    /// [`RawReadConnection`] and [`RawWriteConnection`] types.
    ///
    /// This is meant to help with some types of proxies.
    #[must_use]
    pub fn into_split_raw(self) -> (RawReadConnection, RawWriteConnection) {
        (self.reader.raw, self.writer.raw)
    }
}

#[derive(Debug, Error)]
pub enum ConnectionError {
    #[error("{0}")]
    Io(#[from] io::Error),
}

use socks5_impl::UserKey;

/// An address and authentication method for connecting to a SOCKS5 proxy.
#[derive(Clone, Debug)]
pub struct Proxy {
    pub addr: SocketAddr,
    pub auth: Option<UserKey>,
}

impl Proxy {
    pub fn new(addr: SocketAddr, auth: Option<UserKey>) -> Self {
        Self { addr, auth }
    }
}
impl Display for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "socks5://")?;
        if let Some(auth) = &self.auth {
            write!(f, "{auth}@")?;
        }
        write!(f, "{}", self.addr)
    }
}

#[cfg(feature = "online-mode")]
impl From<Proxy> for reqwest::Proxy {
    fn from(proxy: Proxy) -> Self {
        // network-safe: the URL is made of the socket address alone, which
        // always parses. The credentials are set through `basic_auth` (which
        // encodes them) and never formatted into the URL, so no username or
        // password can make this fail or change which host the URL points at.
        let reqwest_proxy = reqwest::Proxy::all(format!("socks5://{}", proxy.addr))
            .expect("a socks5 URL made of a socket address is always valid");
        match proxy.auth {
            Some(auth) => reqwest_proxy.basic_auth(&auth.username, &auth.password),
            None => reqwest_proxy,
        }
    }
}

impl Connection<ClientboundHandshakePacket, ServerboundHandshakePacket> {
    /// Create a new connection to the given address.
    pub async fn new(address: &SocketAddr) -> Result<Self, ConnectionError> {
        let stream = TcpStream::connect(address).await?;

        // enable tcp_nodelay
        stream.set_nodelay(true)?;

        Self::new_from_stream(stream).await
    }

    /// Create a new connection to the given address and SOCKS5 proxy.
    ///
    /// If you're not using a proxy, use [`Self::new`] instead.
    pub async fn new_with_proxy(
        address: &SocketAddr,
        proxy: Proxy,
    ) -> Result<Self, ConnectionError> {
        let proxy_stream = TcpStream::connect(proxy.addr).await?;

        // enable tcp_nodelay, as `Self::new` does: without it every packet
        // written through the proxy can wait on Nagle's algorithm
        proxy_stream.set_nodelay(true)?;

        let mut stream = BufStream::new(proxy_stream);

        let _ = socks5_impl::client::connect(&mut stream, address, proxy.auth)
            .await
            .map_err(io::Error::other)?;

        // `into_inner` drops whatever is still in the write buffer
        stream.flush().await?;

        Self::new_from_stream(stream.into_inner()).await
    }

    /// Create a new connection from an existing stream.
    ///
    /// Useful if you want to set custom options on the stream. Otherwise, just
    /// use [`Self::new`].
    pub async fn new_from_stream(stream: TcpStream) -> Result<Self, ConnectionError> {
        let socket = socket2::SockRef::from(&stream).try_clone()?;
        let (read_stream, write_stream) = stream.into_split();

        Ok(Connection {
            reader: ReadConnection {
                raw: RawReadConnection {
                    read_stream,
                    buffer: Cursor::new(Vec::new()),
                    compression_threshold: None,
                    dec_cipher: None,
                    socket: Some(Arc::new(socket)),
                },
                _reading: PhantomData,
            },
            writer: WriteConnection {
                raw: RawWriteConnection {
                    write_stream,
                    compression_threshold: None,
                    enc_cipher: None,
                },
                _writing: PhantomData,
            },
        })
    }

    /// Change our state from handshake to login.
    ///
    /// This is the state that is used for logging in.
    #[must_use]
    pub fn login(self) -> Connection<ClientboundLoginPacket, ServerboundLoginPacket> {
        Connection::from(self)
    }

    /// Change our state from handshake to status.
    ///
    /// This is the state that is used for pinging the server.
    #[must_use]
    pub fn status(self) -> Connection<ClientboundStatusPacket, ServerboundStatusPacket> {
        Connection::from(self)
    }
}

impl Connection<ClientboundLoginPacket, ServerboundLoginPacket> {
    /// Change our state from login to configuration.
    ///
    /// This is the state where the server sends us the registries and the
    /// resource pack.
    #[must_use]
    pub fn config(self) -> Connection<ClientboundConfigPacket, ServerboundConfigPacket> {
        Connection::from(self)
    }

    /// Authenticate with Minecraft's servers, which is required to join
    /// online-mode servers.
    ///
    /// This must happen when you get a `ClientboundLoginPacket::Hello` packet.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use azalea_auth::AuthResult;
    /// use azalea_protocol::{
    ///     connect::Connection,
    ///     packets::login::{ClientboundLoginPacket, ServerboundKey},
    /// };
    /// use uuid::Uuid;
    /// # use azalea_protocol::ServerAddress;
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let AuthResult {
    ///     access_token,
    ///     profile,
    /// } = azalea_auth::auth("example@example.com", azalea_auth::AuthOpts::default())
    ///     .await
    ///     .expect("Couldn't authenticate");
    /// #
    /// # let address = ServerAddress::try_from("example@example.com").unwrap();
    /// # let resolved_address = azalea_protocol::resolver::resolve_address(&address).await?;
    ///
    /// let mut conn = Connection::new(&resolved_address).await?;
    ///
    /// // transition to the login state, in a real program we would have done a handshake first
    /// let mut conn = conn.login();
    ///
    /// match conn.read().await? {
    ///     ClientboundLoginPacket::Hello(p) => {
    ///         // tell Mojang we're joining the server & enable encryption
    ///         let e = azalea_crypto::encrypt(&p.public_key, &p.challenge).unwrap();
    ///         conn.authenticate(&access_token, &profile.id, e.secret_key, &p, None)
    ///             .await?;
    ///         conn.write(ServerboundKey {
    ///             key_bytes: e.encrypted_public_key,
    ///             encrypted_challenge: e.encrypted_challenge,
    ///         })
    ///         .await?;
    ///         conn.set_encryption_key(e.secret_key);
    ///     }
    ///     _ => {}
    /// }
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "online-mode")]
    pub async fn authenticate(
        &self,
        access_token: &str,
        uuid: &Uuid,
        private_key: [u8; 16],
        packet: &ClientboundHello,
        sessionserver_proxy: Option<Proxy>,
    ) -> Result<(), ClientSessionServerError> {
        use azalea_auth::sessionserver::{self, SessionServerJoinOpts};

        sessionserver::join(SessionServerJoinOpts {
            access_token,
            public_key: &packet.public_key,
            private_key: &private_key,
            uuid,
            server_id: &packet.server_id,
            proxy: sessionserver_proxy.map(Proxy::into),
        })
        .await
    }
}

impl Connection<ServerboundHandshakePacket, ClientboundHandshakePacket> {
    /// Change our state from handshake to login.
    ///
    /// This is the state that is used while negotiating encryption and
    /// authenticating with Mojang.
    #[must_use]
    pub fn login(self) -> Connection<ServerboundLoginPacket, ClientboundLoginPacket> {
        Connection::from(self)
    }

    /// Change our state from handshake to status.
    ///
    /// This is the state that is used for pinging the server.
    #[must_use]
    pub fn status(self) -> Connection<ServerboundStatusPacket, ClientboundStatusPacket> {
        Connection::from(self)
    }
}

impl Connection<ServerboundLoginPacket, ClientboundLoginPacket> {
    /// Change our state from login to game.
    ///
    /// This is the state that's used when the client is actually in the game.
    #[must_use]
    pub fn game(self) -> Connection<ServerboundGamePacket, ClientboundGamePacket> {
        Connection::from(self)
    }

    /// Verify connecting clients have authenticated with Minecraft's servers.
    /// This must happen after the client sends a `ServerboundLoginPacket::Key`
    /// packet.
    #[cfg(feature = "online-mode")]
    pub async fn authenticate(
        &self,
        username: &str,
        public_key: &[u8],
        private_key: &[u8; 16],
        ip: Option<&str>,
    ) -> Result<GameProfile, ServerSessionServerError> {
        azalea_auth::sessionserver::serverside_auth(username, public_key, private_key, ip).await
    }

    /// Change our state back to configuration.
    #[must_use]
    pub fn config(self) -> Connection<ServerboundConfigPacket, ClientboundConfigPacket> {
        Connection::from(self)
    }
}

impl Connection<ServerboundConfigPacket, ClientboundConfigPacket> {
    /// Change our state from configuration to game.
    ///
    /// This is the state that's used when the client is actually in the world.
    #[must_use]
    pub fn game(self) -> Connection<ServerboundGamePacket, ClientboundGamePacket> {
        Connection::from(self)
    }
}

impl Connection<ClientboundConfigPacket, ServerboundConfigPacket> {
    /// Change our state from configuration to game.
    ///
    /// This is the state that's used when the client is actually in the world.
    #[must_use]
    pub fn game(self) -> Connection<ClientboundGamePacket, ServerboundGamePacket> {
        Connection::from(self)
    }
}

impl Connection<ClientboundGamePacket, ServerboundGamePacket> {
    /// Change our state back to configuration.
    #[must_use]
    pub fn config(self) -> Connection<ClientboundConfigPacket, ServerboundConfigPacket> {
        Connection::from(self)
    }
}
impl Connection<ServerboundGamePacket, ClientboundGamePacket> {
    /// Change our state back to configuration.
    #[must_use]
    pub fn config(self) -> Connection<ServerboundConfigPacket, ClientboundConfigPacket> {
        Connection::from(self)
    }
}

// rust doesn't let us implement From because allegedly it conflicts with
// `core`'s "impl<T> From<T> for T" so we do this instead
impl<R1, W1> Connection<R1, W1>
where
    R1: ProtocolPacket + Debug,
    W1: ProtocolPacket + Debug,
{
    /// Creates a `Connection` of a type from a `Connection` of another type.
    /// Useful for servers or custom packets.
    #[must_use]
    pub fn from<R2, W2>(connection: Connection<R1, W1>) -> Connection<R2, W2>
    where
        R2: ProtocolPacket + Debug,
        W2: ProtocolPacket + Debug,
    {
        Connection {
            reader: ReadConnection {
                raw: connection.reader.raw,
                _reading: PhantomData,
            },
            writer: WriteConnection {
                raw: connection.writer.raw,
                _writing: PhantomData,
            },
        }
    }

    /// Convert an existing `TcpStream` into a `Connection`. Useful for servers.
    pub fn wrap(stream: TcpStream) -> Connection<R1, W1> {
        let (read_stream, write_stream) = stream.into_split();

        Connection {
            reader: ReadConnection {
                raw: RawReadConnection {
                    read_stream,
                    buffer: Cursor::new(Vec::new()),
                    compression_threshold: None,
                    dec_cipher: None,
                    socket: None,
                },
                _reading: PhantomData,
            },
            writer: WriteConnection {
                raw: RawWriteConnection {
                    write_stream,
                    compression_threshold: None,
                    enc_cipher: None,
                },
                _writing: PhantomData,
            },
        }
    }

    /// Convert from a `Connection` into a `TcpStream`. Useful for servers.
    pub fn unwrap(self) -> Result<TcpStream, ReuniteError> {
        self.reader
            .raw
            .read_stream
            .reunite(self.writer.raw.write_stream)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;
    use crate::{
        packets::login::ClientboundLoginCompression,
        write::{encode_to_network_packet, serialize_packet},
    };

    fn login_compression(compression_threshold: i32) -> ClientboundLoginPacket {
        ClientboundLoginPacket::LoginCompression(ClientboundLoginCompression {
            compression_threshold,
        })
    }

    /// The server's first encrypted packets can already be in our buffer
    /// when the key is set (read along with the plaintext packet before
    /// them). They must be decrypted too, not parsed as plaintext.
    #[tokio::test]
    async fn set_encryption_key_decrypts_bytes_already_buffered() {
        let key = [3; 16];
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = encode_to_network_packet(
                &serialize_packet(&login_compression(1)).unwrap(),
                None,
                &mut None,
            )
            .unwrap();
            // everything after the first packet is encrypted
            let mut cipher = Some(azalea_crypto::create_cipher(&key).0);
            for threshold in [2, 3] {
                bytes.extend(
                    encode_to_network_packet(
                        &serialize_packet(&login_compression(threshold)).unwrap(),
                        None,
                        &mut cipher,
                    )
                    .unwrap(),
                );
            }
            // one write, so the client reads all of it at once
            stream.write_all(&bytes).await.unwrap();
            stream.flush().await.unwrap();
            // keep the socket open until the client is done
            let _ = stream.read(&mut [0; 1]).await;
        });

        let mut conn = Connection::new(&address).await.unwrap().login();
        // let the whole write arrive before the first read
        tokio::time::sleep(Duration::from_millis(100)).await;

        assert_eq!(conn.read().await.unwrap(), login_compression(1));
        assert!(
            conn.reader.raw.buffer.get_ref().len() as u64 > conn.reader.raw.buffer.position(),
            "the encrypted packets should already be buffered"
        );
        conn.set_encryption_key(key);
        assert_eq!(conn.read().await.unwrap(), login_compression(2));
        assert_eq!(conn.read().await.unwrap(), login_compression(3));

        drop(conn);
        server.await.unwrap();
    }

    /// A SOCKS5 proxy that accepts one unauthenticated CONNECT and then
    /// sends `greeting` as the proxied server.
    async fn one_shot_socks5_proxy(greeting: Vec<u8>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // method selection: version, method count, methods
            let mut head = [0; 2];
            stream.read_exact(&mut head).await.unwrap();
            let mut methods = vec![0; head[1] as usize];
            stream.read_exact(&mut methods).await.unwrap();
            stream.write_all(&[5, 0]).await.unwrap();
            // CONNECT to an IPv4 address: ver, cmd, rsv, atyp, addr, port
            let mut request = [0; 10];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(&request[..4], &[5, 1, 0, 1]);
            stream
                .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
            stream.write_all(&greeting).await.unwrap();
            let _ = stream.read(&mut [0; 1]).await;
        });
        (address, task)
    }

    #[tokio::test]
    async fn proxied_connection_has_nodelay_and_reads_through_the_proxy() {
        let greeting = encode_to_network_packet(
            &serialize_packet(&login_compression(7)).unwrap(),
            None,
            &mut None,
        )
        .unwrap();
        let (proxy_address, proxy) = one_shot_socks5_proxy(greeting).await;

        let target: SocketAddr = "192.0.2.1:25565".parse().unwrap();
        let conn = Connection::new_with_proxy(&target, Proxy::new(proxy_address, None))
            .await
            .unwrap();
        let socket = conn.reader.raw.socket.clone().unwrap();
        assert!(socket.tcp_nodelay().unwrap());

        let mut conn = conn.login();
        assert_eq!(conn.read().await.unwrap(), login_compression(7));

        drop(conn);
        proxy.await.unwrap();
    }

    /// Credentials with URL syntax in them used to end up in the proxy URL.
    #[cfg(feature = "online-mode")]
    #[test]
    fn reqwest_proxy_accepts_any_credentials() {
        let address: SocketAddr = "127.0.0.1:1080".parse().unwrap();
        for (username, password) in [
            ("user", "pass"),
            ("", ""),
            ("us:er@evil.example/", "p@ss:w/rd?#%zz"),
            ("ユーザー", " "),
        ] {
            let auth = UserKey::new(username, password);
            let _: reqwest::Proxy = Proxy::new(address, Some(auth)).into();
        }
        let _: reqwest::Proxy = Proxy::new("[::1]:1080".parse().unwrap(), None).into();
    }
}
