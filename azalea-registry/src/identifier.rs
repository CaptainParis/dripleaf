//! An arbitrary identifier or resource location.

use std::{
    fmt::{self, Debug, Display},
    hash::{Hash, Hasher},
    io::{self, Cursor, Write},
    num::NonZeroUsize,
    str::FromStr,
};

use azalea_buf::{AzBuf, AzBufVar, BufReadError};
#[cfg(feature = "serde")]
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use simdnbt::{FromNbtTag, ToNbtTag, owned::NbtTag};

/// An identifier, like `minecraft:stone` or `brigadier:number`.
///
/// All registry variants can be converted to an identifier.
///
/// This was formerly called a `ResourceLocation`.
#[doc(alias = "ResourceLocation")]
#[derive(Clone, Default, Eq)]
pub struct Identifier {
    // empty namespaces aren't allowed so NonZero is fine.
    colon_index: Option<NonZeroUsize>,
    inner: Box<str>,
}

const _: () = assert!(size_of::<Identifier>() == 24);

static DEFAULT_NAMESPACE: &str = "minecraft";
// static REALMS_NAMESPACE: &str = "realms";

impl Identifier {
    pub fn new(resource_string: impl Into<String>) -> Identifier {
        Self::from_owned(resource_string.into())
    }

    fn from_owned(resource_string: String) -> Identifier {
        let (namespace, path) = split(&resource_string);
        // with a namespace, `inner` is the whole string and this is its colon
        let colon_index = namespace.and_then(|namespace| NonZeroUsize::new(namespace.len()));
        let inner = if namespace.is_none() && path.len() < resource_string.len() {
            // the leading colon of an empty namespace isn't kept
            Box::from(path)
        } else {
            resource_string.into_boxed_str()
        };

        Self { colon_index, inner }
    }

    pub fn namespace(&self) -> &str {
        if let Some(colon_index) = self.colon_index {
            &self.inner[0..colon_index.get()]
        } else {
            DEFAULT_NAMESPACE
        }
    }
    pub fn path(&self) -> &str {
        if let Some(colon_index) = self.colon_index {
            &self.inner[(colon_index.get() + 1)..]
        } else {
            &self.inner
        }
    }
}
/// Splits a string into the namespace that it names, if it names one, and
/// its path.
///
/// Only the first colon separates the two. A string that starts with a colon
/// names no namespace, and the rest of it is the path.
fn split(resource_string: &str) -> (Option<&str>, &str) {
    match resource_string.split_once(':') {
        Some(("", path)) => (None, path),
        Some((namespace, path)) => (Some(namespace), path),
        None => (None, resource_string),
    }
}

/// The path of the identifier that a string spells, if that identifier is in
/// the default namespace (`minecraft`).
///
/// This is `Identifier::new(resource_string)`, a check of its namespace and
/// its `path()`, without the allocation.
pub(crate) fn path_in_default_namespace(resource_string: &str) -> Option<&str> {
    let (namespace, path) = split(resource_string);
    namespace
        .is_none_or(|namespace| namespace == DEFAULT_NAMESPACE)
        .then_some(path)
}

impl PartialEq for Identifier {
    fn eq(&self, other: &Self) -> bool {
        self.namespace() == other.namespace() && self.path() == other.path()
    }
}
impl Hash for Identifier {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let namespace = self.namespace();
        if namespace != DEFAULT_NAMESPACE {
            namespace.hash(state);
        }
        self.path().hash(state);
    }
}

impl Display for Identifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.colon_index.is_some() {
            write!(f, "{}", self.inner)
        } else {
            write!(f, "{DEFAULT_NAMESPACE}:{}", self.inner)
        }
    }
}
impl Debug for Identifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}
impl FromStr for Identifier {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Identifier::new(s))
    }
}
impl From<&str> for Identifier {
    fn from(s: &str) -> Self {
        Identifier::new(s)
    }
}

impl AzBuf for Identifier {
    const MIN_ENCODED_SIZE: usize = 1; // a string's VarInt length

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        let location_string = String::azalea_read(buf)?;
        Ok(Identifier::from_owned(location_string))
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        let prefix_len = if self.colon_index.is_some() {
            0
        } else {
            DEFAULT_NAMESPACE.len() + 1
        };
        let len = self.inner.len() + prefix_len;
        if len > 32767 {
            let units = prefix_len + self.inner.encode_utf16().count();
            if units > 32767 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("String too big (was {units} characters, max 32767)"),
                ));
            }
        }
        (len as u32).azalea_write_var(buf)?;
        if self.colon_index.is_none() {
            buf.write_all(DEFAULT_NAMESPACE.as_bytes())?;
            buf.write_all(b":")?;
        }
        buf.write_all(self.inner.as_bytes())
    }
}

#[cfg(feature = "serde")]
impl Serialize for Identifier {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if self.colon_index.is_some() {
            // `inner` is the whole identifier
            serializer.serialize_str(&self.inner)
        } else {
            // the namespace has to be put in front, which a serializer can do
            // without a `String` in between
            serializer.collect_str(self)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for Identifier {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        if s.contains(':') {
            Ok(Identifier::from_owned(s))
        } else {
            Err(de::Error::invalid_value(
                de::Unexpected::Str(&s),
                &"a valid Identifier",
            ))
        }
    }
}

impl FromNbtTag for Identifier {
    fn from_nbt_tag(tag: simdnbt::borrow::NbtTag) -> Option<Self> {
        tag.string().and_then(|s| s.to_str().parse().ok())
    }
}

impl ToNbtTag for Identifier {
    fn to_nbt_tag(self) -> NbtTag {
        let string = if self.colon_index.is_some() {
            // `inner` is the whole identifier, so there's nothing to format
            String::from(self.inner)
        } else {
            self.to_string()
        };
        NbtTag::String(string.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_identifier() {
        let r = Identifier::new("abcdef:ghijkl");
        assert_eq!(r.namespace(), "abcdef");
        assert_eq!(r.path(), "ghijkl");
    }
    #[test]
    fn no_namespace() {
        let r = Identifier::new("azalea");
        assert_eq!(r.namespace(), "minecraft");
        assert_eq!(r.path(), "azalea");
    }
    #[test]
    fn colon_start() {
        let r = Identifier::new(":azalea");
        assert_eq!(r.namespace(), "minecraft");
        assert_eq!(r.path(), "azalea");
    }
    #[test]
    fn colon_end() {
        let r = Identifier::new("azalea:");
        assert_eq!(r.namespace(), "azalea");
        assert_eq!(r.path(), "");
    }

    /// `split` is what `Identifier::new` and the registry names that are
    /// parsed without an `Identifier` both read a string with.
    #[test]
    fn split_namespace_and_path() {
        assert_eq!(split("abcdef:ghijkl"), (Some("abcdef"), "ghijkl"));
        assert_eq!(split("azalea"), (None, "azalea"));
        assert_eq!(split(":azalea"), (None, "azalea"));
        assert_eq!(split("azalea:"), (Some("azalea"), ""));
        assert_eq!(split("a:b:c"), (Some("a"), "b:c"));
        assert_eq!(split("::a"), (None, ":a"));
        assert_eq!(split(":a:b"), (None, "a:b"));
        assert_eq!(split(":"), (None, ""));
        assert_eq!(split(""), (None, ""));
    }
    #[test]
    fn path_in_default_namespace_is_the_path_of_the_identifier() {
        for string in [
            "stone",
            "minecraft:stone",
            ":stone",
            "other:stone",
            "minecraft:minecraft:stone",
            "minecraft::stone",
            "::stone",
            ":other:stone",
            "minecraft:",
            "stone:",
            ":",
            "",
            "Minecraft:stone",
            "minecraftt:stone",
            "minecraf:stone",
        ] {
            let ident = Identifier::new(string);
            let expected = (ident.namespace() == "minecraft").then(|| ident.path());
            assert_eq!(path_in_default_namespace(string), expected, "{string:?}");
        }
        assert_eq!(
            path_in_default_namespace(":other:stone"),
            Some("other:stone")
        );
        assert_eq!(path_in_default_namespace("other:stone"), None);
    }
    /// A leading colon isn't stored, and the identifier compares and prints
    /// like the same one with its namespace spelled out.
    #[test]
    fn colon_start_is_the_default_namespace() {
        let r = Identifier::new(":a:b");
        assert_eq!(r.namespace(), "minecraft");
        assert_eq!(r.path(), "a:b");
        assert_eq!(r.to_string(), "minecraft:a:b");
        assert_eq!(&*r.inner, "a:b");
        assert_eq!(
            Identifier::new(":azalea"),
            Identifier::new("minecraft:azalea")
        );
        assert_eq!(Identifier::new(":"), Identifier::new(""));
    }

    #[test]
    fn azbuf_identifier() {
        let mut buf = Vec::new();
        Identifier::new("minecraft:dirt")
            .azalea_write(&mut buf)
            .unwrap();

        let mut buf = Cursor::new(&buf[..]);

        assert_eq!(
            Identifier::azalea_read(&mut buf).unwrap(),
            Identifier::new("minecraft:dirt")
        );
    }

    #[test]
    fn azbuf_identifier_no_namespace() {
        let mut buf = Vec::new();
        Identifier::new("dirt").azalea_write(&mut buf).unwrap();
        let mut expected = Vec::new();
        String::from("minecraft:dirt")
            .azalea_write(&mut expected)
            .unwrap();
        assert_eq!(buf, expected);
        let mut buf = Cursor::new(&buf[..]);
        let read = Identifier::azalea_read(&mut buf).unwrap();
        assert_eq!(read, Identifier::new("minecraft:dirt"));
        assert_eq!(read.namespace(), "minecraft");
        assert_eq!(read.path(), "dirt");
    }
}
