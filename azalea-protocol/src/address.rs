use std::{
    fmt::{self, Debug, Display},
    net::{Ipv6Addr, SocketAddr},
    str::FromStr,
};

use crate::{resolve::resolve_address, resolver::ResolveError};

/// Something that might be able to be parsed and looked up as a server address.
///
/// This is typically used by Azalea as a generic argument, so the user can
/// choose to pass either a string or an already-resolved address.
pub trait ResolvableAddr: Debug + Clone {
    fn server_addr(self) -> Result<ServerAddr, ResolveError>;
    fn resolve(self) -> impl Future<Output = Result<ResolvedAddr, ResolveError>> + Send;
}
impl<T: TryInto<ServerAddr, Error = ServerAddrParseError> + Debug + Send + Clone> ResolvableAddr
    for T
{
    fn server_addr(self) -> Result<ServerAddr, ResolveError> {
        self.try_into()
            .map_err(|_| "failed to parse address".into())
    }

    async fn resolve(self) -> Result<ResolvedAddr, ResolveError> {
        ResolvedAddr::new(self.server_addr()?).await
    }
}

impl ResolvableAddr for &ResolvedAddr {
    fn server_addr(self) -> Result<ServerAddr, ResolveError> {
        Ok(self.server.clone())
    }

    async fn resolve(self) -> Result<ResolvedAddr, ResolveError> {
        Ok(self.clone())
    }
}

/// A host and port. It's possible that the port doesn't resolve to anything.
///
/// The host is a domain name or an IP address. An IPv6 address is stored
/// without brackets (`::1`), and written with them (`[::1]:25565`) by
/// [`Display`].
///
/// # Examples
///
/// `ServerAddr` implements TryFrom<&str>, so you can use it like this:
/// ```
/// use azalea_protocol::address::ServerAddr;
///
/// let addr = ServerAddr::try_from("localhost:25565").unwrap();
/// assert_eq!(addr.host, "localhost");
/// assert_eq!(addr.port, 25565);
///
/// // IPv6 addresses work with or without brackets (the brackets are needed
/// // to give a port)
/// let addr = ServerAddr::try_from("[2001:db8::1]:25566").unwrap();
/// assert_eq!(addr.host, "2001:db8::1");
/// assert_eq!(addr.port, 25566);
/// assert_eq!(addr.to_string(), "[2001:db8::1]:25566");
/// assert_eq!(ServerAddr::try_from("::1").unwrap().port, 25565);
/// ```
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ServerAddr {
    pub host: String,
    pub port: u16,
}

/// The port of a server address that doesn't give one.
pub const DEFAULT_PORT: u16 = 25565;

/// An empty error type that's used when we fail to convert a type to a
/// `ServerAddr`.
///
/// You usually want to use the [`ResolvableAddr`] type instead, which works
/// with [`ResolveError`]s.
#[derive(Debug)]
pub struct ServerAddrParseError;

impl FromStr for ServerAddr {
    type Err = ServerAddrParseError;

    /// Convert a Minecraft server address (`host:port`, the port is optional)
    /// to a `ServerAddress`.
    ///
    /// An IPv6 address can be given bare (`::1`, with the default port) or in
    /// brackets (`[::1]` or `[::1]:25565`), as in vanilla's server address
    /// field.
    fn from_str(string: &str) -> Result<Self, Self::Err> {
        if string.is_empty() {
            return Err(ServerAddrParseError);
        }
        let (host, port) = if let Some(bracketed) = string.strip_prefix('[') {
            // [ipv6] or [ipv6]:port
            let (host, rest) = bracketed.split_once(']').ok_or(ServerAddrParseError)?;
            if Ipv6Addr::from_str(host).is_err() {
                return Err(ServerAddrParseError);
            }
            let port = match rest.strip_prefix(':') {
                Some(port) => Some(port),
                None if rest.is_empty() => None,
                None => return Err(ServerAddrParseError),
            };
            (host, port)
        } else if Ipv6Addr::from_str(string).is_ok() {
            // a bare IPv6 address: its colons aren't a port separator
            (string, None)
        } else {
            match string.split_once(':') {
                Some((host, port)) => {
                    if host.is_empty() || port.contains(':') {
                        return Err(ServerAddrParseError);
                    }
                    (host, Some(port))
                }
                None => (string, None),
            }
        };
        let port = match port {
            Some(port) => u16::from_str(port).ok().ok_or(ServerAddrParseError)?,
            None => DEFAULT_PORT,
        };
        Ok(ServerAddr {
            host: host.to_owned(),
            port,
        })
    }
}
impl TryFrom<&str> for ServerAddr {
    type Error = ServerAddrParseError;

    /// Same as [`ServerAddr::from_str`].
    fn try_from(string: &str) -> Result<Self, Self::Error> {
        string.parse()
    }
}
impl TryFrom<String> for ServerAddr {
    type Error = ServerAddrParseError;

    fn try_from(string: String) -> Result<Self, Self::Error> {
        ServerAddr::try_from(string.as_str())
    }
}

impl From<SocketAddr> for ServerAddr {
    /// Convert an existing `SocketAddr` into a `ServerAddress`.
    ///
    /// This just converts the IP to a string and passes along the port. The
    /// resolver will realize it's already an IP address and not do any DNS
    /// requests.
    fn from(addr: SocketAddr) -> Self {
        ServerAddr {
            host: addr.ip().to_string(),
            port: addr.port(),
        }
    }
}

impl Display for ServerAddr {
    /// Writes `host:port`, with the host in brackets if it's an IPv6 address
    /// (so that the result parses back to the same address).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

/// Serde deserialization for ServerAddress.
///
/// This is useful if you're storing the server address in a config file.
impl<'de> serde::Deserialize<'de> for ServerAddr {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let string = String::deserialize(deserializer)?;
        ServerAddr::try_from(string.as_str())
            .map_err(|_| serde::de::Error::custom("failed to parse address"))
    }
}

/// Serde serialization for ServerAddress.
///
/// This uses the Display impl, so it will serialize to a string.
impl serde::Serialize for ServerAddr {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

/// An address that may be used to connect to a Minecraft server.
#[derive(Clone, Debug)]
pub struct ResolvedAddr {
    /// The initial address that we passed when trying to connect.
    ///
    /// This is necessary because clients send this to the server when they
    /// connect.
    pub server: ServerAddr,
    /// The IP and port that we will actually connect to.
    pub socket: SocketAddr,
}

impl ResolvedAddr {
    pub async fn new(server: impl Into<ServerAddr>) -> Result<Self, ResolveError> {
        let server = server.into();
        let socket = resolve_address(&server).await?;
        Ok(Self { server, socket })
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::ServerAddr;

    #[test]
    fn rejects_extra_colon_and_empty_host() {
        assert!(ServerAddr::try_from("localhost:25565:extra").is_err());
        assert!(ServerAddr::try_from(":25565").is_err());
        assert!(ServerAddr::try_from("").is_err());
        assert_eq!(ServerAddr::try_from("localhost").unwrap().port, 25565);
        assert_eq!(ServerAddr::try_from("localhost:1234").unwrap().port, 1234);
    }

    fn parsed(string: &str) -> (String, u16) {
        let addr = ServerAddr::try_from(string).unwrap();
        (addr.host, addr.port)
    }

    #[test]
    fn parses_ipv6_addresses() {
        assert_eq!(parsed("[::1]:25566"), ("::1".to_owned(), 25566));
        assert_eq!(parsed("[::1]"), ("::1".to_owned(), 25565));
        assert_eq!(parsed("::1"), ("::1".to_owned(), 25565));
        assert_eq!(
            parsed("2001:db8::8a2e:370:7334"),
            ("2001:db8::8a2e:370:7334".to_owned(), 25565)
        );
        assert_eq!(
            parsed("[2001:db8::8a2e:370:7334]:1"),
            ("2001:db8::8a2e:370:7334".to_owned(), 1)
        );
        // IPv4 and names are unchanged
        assert_eq!(parsed("127.0.0.1:1234"), ("127.0.0.1".to_owned(), 1234));
        assert_eq!(parsed("example.com"), ("example.com".to_owned(), 25565));
    }

    #[test]
    fn from_str_and_try_from_agree() {
        for string in [
            "localhost",
            "[::1]:25566",
            "example.com:1",
            "",
            ":1",
            "[::1",
        ] {
            assert_eq!(
                string.parse::<ServerAddr>().ok(),
                ServerAddr::try_from(string).ok(),
                "{string}"
            );
            assert_eq!(
                ServerAddr::try_from(string.to_owned()).ok(),
                ServerAddr::try_from(string).ok(),
                "{string}"
            );
        }
    }

    #[test]
    fn rejects_malformed_ipv6_addresses() {
        for string in [
            "[::1",
            "[::1]25565",
            "[::1]:",
            "[::1]:65536",
            "[::1]:1:2",
            "[]",
            "[localhost]:25565",
            "[127.0.0.1]:25565",
            "::1]:25565",
            "1:2:3",
        ] {
            assert!(ServerAddr::try_from(string).is_err(), "{string}");
        }
    }

    #[test]
    fn display_brackets_ipv6_and_round_trips() {
        for (string, displayed) in [
            ("::1", "[::1]:25565"),
            ("[2001:db8::1]:1234", "[2001:db8::1]:1234"),
            ("localhost", "localhost:25565"),
            ("127.0.0.1:1", "127.0.0.1:1"),
        ] {
            let addr = ServerAddr::try_from(string).unwrap();
            assert_eq!(addr.to_string(), displayed);
            assert_eq!(ServerAddr::try_from(displayed).unwrap(), addr);
        }

        // a SocketAddr converts to the same thing its string parses to
        let socket: SocketAddr = "[2001:db8::1]:1234".parse().unwrap();
        let addr = ServerAddr::from(socket);
        assert_eq!(addr.host, "2001:db8::1");
        assert_eq!(addr.to_string(), socket.to_string());
    }
}
