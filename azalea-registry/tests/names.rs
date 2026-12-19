//! The names that registry values are parsed from and written as.
//!
//! These conversions are on the paths that read and write NBT and JSON, so
//! they avoid building an [`Identifier`] or a `String` where they can. The
//! strings they accept and produce are pinned here.

use std::io::Cursor;

use azalea_registry::{
    DataRegistryKey, DataRegistryKeyRef, Registry,
    builtin::{BlockKind, ItemKind, SoundEvent},
    data::EnchantmentKey,
    identifier::Identifier,
};
use simdnbt::{FromNbtTag, ToNbtTag, owned::NbtTag};

/// What `Identifier::new` makes of each string, as `(namespace, path)`.
const IDENTIFIER_PARTS: &[(&str, (&str, &str))] = &[
    ("stone", ("minecraft", "stone")),
    ("minecraft:stone", ("minecraft", "stone")),
    // a leading colon is the default namespace
    (":stone", ("minecraft", "stone")),
    ("other:stone", ("other", "stone")),
    // only the first colon separates
    (
        "minecraft:minecraft:stone",
        ("minecraft", "minecraft:stone"),
    ),
    ("minecraft::stone", ("minecraft", ":stone")),
    ("a:b:c", ("a", "b:c")),
    // and after a leading colon, none does
    ("::stone", ("minecraft", ":stone")),
    (":other:stone", ("minecraft", "other:stone")),
    ("stone:", ("stone", "")),
    ("minecraft:", ("minecraft", "")),
    (":", ("minecraft", "")),
    ("", ("minecraft", "")),
    ("Minecraft:stone", ("Minecraft", "stone")),
    (" stone", ("minecraft", " stone")),
    ("minecraft: stone", ("minecraft", " stone")),
    ("ströme:ñ", ("ströme", "ñ")),
];

#[test]
fn identifier_namespace_and_path() {
    for &(string, (namespace, path)) in IDENTIFIER_PARTS {
        let ident = Identifier::new(string);
        assert_eq!(
            (ident.namespace(), ident.path()),
            (namespace, path),
            "{string:?}"
        );
        assert_eq!(
            ident.to_string(),
            format!("{namespace}:{path}"),
            "{string:?}"
        );
        assert_eq!(string.parse::<Identifier>().unwrap(), ident, "{string:?}");
    }
}

/// A registry value parses from exactly the strings whose identifier is its
/// own: `minecraft` is the namespace when none is given.
#[test]
fn builtin_from_str_defaults_the_namespace() {
    for &(string, (namespace, path)) in IDENTIFIER_PARTS {
        let expected = (namespace == "minecraft" && path == "stone").then_some(BlockKind::Stone);
        assert_eq!(string.parse::<BlockKind>().ok(), expected, "{string:?}");
        assert_eq!(
            BlockKind::try_from(&Identifier::new(string)).ok(),
            expected,
            "{string:?}"
        );
    }
    assert_eq!("stone".parse(), Ok(BlockKind::Stone));
    assert_eq!("minecraft:stone".parse(), Ok(BlockKind::Stone));
    assert_eq!(":stone".parse(), Ok(BlockKind::Stone));
    assert_eq!("other:stone".parse::<BlockKind>(), Err(()));
    assert_eq!("Stone".parse::<BlockKind>(), Err(()));
    assert_eq!("minecraft:not_a_block".parse::<BlockKind>(), Err(()));
    // a name of another registry
    assert_eq!("minecraft:stick".parse::<BlockKind>(), Err(()));
    assert_eq!("minecraft:stick".parse(), Ok(ItemKind::Stick));
}

fn every<R: Registry>() -> impl Iterator<Item = R> {
    (0..).map_while(R::from_u32)
}

fn names_round_trip<R>()
where
    R: Registry + std::fmt::Debug + std::fmt::Display + std::str::FromStr,
    R: for<'a> TryFrom<&'a Identifier>,
    Identifier: From<R>,
{
    for (id, value) in every::<R>().enumerate() {
        assert_eq!(value.to_u32() as usize, id);
        let name = value.to_string();
        let path = name.strip_prefix("minecraft:").expect("a vanilla name");
        assert!(!path.contains(':'), "{name}");
        assert_eq!(name.parse::<R>().ok(), Some(value));
        assert_eq!(path.parse::<R>().ok(), Some(value));
        assert_eq!(format!(":{path}").parse::<R>().ok(), Some(value));
        assert_eq!(format!("other:{path}").parse::<R>().ok(), None);

        let ident = Identifier::from(value);
        assert_eq!(ident.to_string(), name);
        assert_eq!(R::try_from(&ident).ok(), Some(value));
    }
}

#[test]
fn every_builtin_name_round_trips() {
    names_round_trip::<BlockKind>();
    names_round_trip::<ItemKind>();
    // names with dots in them
    names_round_trip::<SoundEvent>();
    assert_eq!(every::<BlockKind>().count(), 1095);
    assert_eq!(BlockKind::Stone.to_str(), "minecraft:stone");
}

/// The NBT string tag of `string`, as it is on the wire.
fn string_tag_bytes(string: &str) -> Vec<u8> {
    let mut bytes = vec![8];
    bytes.extend((string.len() as u16).to_be_bytes());
    bytes.extend(string.as_bytes());
    bytes
}

fn from_nbt_string<T: FromNbtTag>(string: &str) -> Option<T> {
    let bytes = string_tag_bytes(string);
    let tag = simdnbt::borrow::read_tag(&mut Cursor::new(&bytes[..])).unwrap();
    T::from_nbt_tag(tag.as_tag())
}

fn nbt_string(tag: NbtTag) -> String {
    match tag {
        NbtTag::String(string) => string.to_str().into_owned(),
        other => panic!("{other:?} is not a string"),
    }
}

#[test]
fn builtin_nbt_is_the_full_name() {
    assert_eq!(nbt_string(BlockKind::Stone.to_nbt_tag()), "minecraft:stone");
    for value in every::<ItemKind>() {
        assert_eq!(nbt_string(value.to_nbt_tag()), value.to_str());
        assert_eq!(from_nbt_string(value.to_str()), Some(value));
    }
    for &(string, (namespace, path)) in IDENTIFIER_PARTS {
        // the multi-byte names aren't plain ASCII, the path simdnbt copies
        let expected = (namespace == "minecraft" && path == "stone").then_some(BlockKind::Stone);
        assert_eq!(from_nbt_string::<BlockKind>(string), expected, "{string:?}");
    }

    // a tag that isn't a string
    let int = simdnbt::borrow::read_tag(&mut Cursor::new(&[3, 0, 0, 0, 1][..])).unwrap();
    assert_eq!(BlockKind::from_nbt_tag(int.as_tag()), None);
}

#[test]
fn identifier_nbt_is_the_full_name() {
    for &(string, (namespace, path)) in IDENTIFIER_PARTS {
        let full = format!("{namespace}:{path}");
        assert_eq!(nbt_string(Identifier::new(string).to_nbt_tag()), full);
        let read = from_nbt_string::<Identifier>(string).unwrap();
        assert_eq!((read.namespace(), read.path()), (namespace, path));
    }
    // MUTF-8 writes a character outside the BMP as a surrogate pair
    let astral = Identifier::new("a:\u{1f600}");
    let NbtTag::String(written) = astral.clone().to_nbt_tag() else {
        panic!()
    };
    assert_eq!(written.as_bytes().len(), "a:".len() + 6);
    assert_eq!(written.to_str(), "a:\u{1f600}");
}

#[test]
fn data_registry_keys_and_identifiers() {
    for string in ["sharpness", "minecraft:sharpness", ":sharpness"] {
        let ident = Identifier::new(string);
        assert_eq!(
            EnchantmentKey::from(ident.clone()),
            EnchantmentKey::Sharpness
        );
        assert_eq!(
            <EnchantmentKey as DataRegistryKey>::from_ident(ident.clone()),
            EnchantmentKey::Sharpness
        );
        assert_eq!(
            <EnchantmentKey<&Identifier>>::from(&ident),
            EnchantmentKey::Sharpness
        );
        assert_eq!(
            from_nbt_string::<EnchantmentKey>(string),
            Some(EnchantmentKey::Sharpness)
        );
    }
    for string in [
        "other:sharpness",
        "minecraft:not_an_enchantment",
        "Sharpness",
        "minecraft:minecraft:sharpness",
        "::sharpness",
        "sharpness:",
        "",
        "ströme:ñ",
    ] {
        let ident = Identifier::new(string);
        assert_eq!(
            EnchantmentKey::from(ident.clone()),
            EnchantmentKey::Other(ident.clone()),
            "{string:?}"
        );
        let borrowed = <EnchantmentKey<&Identifier>>::from(&ident);
        assert_eq!(borrowed, EnchantmentKey::Other(&ident), "{string:?}");
        assert_eq!(
            DataRegistryKeyRef::to_owned(borrowed.clone()),
            EnchantmentKey::Other(ident.clone())
        );
        assert_eq!(DataRegistryKeyRef::into_ident(borrowed), ident);
        assert_eq!(
            from_nbt_string::<EnchantmentKey>(string),
            Some(EnchantmentKey::Other(ident.clone())),
            "{string:?}"
        );
        assert_eq!(
            DataRegistryKey::into_ident(EnchantmentKey::Other(ident.clone())),
            ident
        );
        assert_eq!(
            Identifier::from(EnchantmentKey::Other(ident.clone())),
            ident
        );
    }

    for key in EnchantmentKey::ALL {
        let ident = DataRegistryKey::into_ident(key.clone());
        assert_eq!(ident.namespace(), "minecraft");
        assert_eq!(&EnchantmentKey::from(ident.clone()), key);
        assert_eq!(
            from_nbt_string::<EnchantmentKey>(&ident.to_string()).as_ref(),
            Some(key)
        );
        assert_eq!(
            from_nbt_string::<EnchantmentKey>(ident.path()).as_ref(),
            Some(key)
        );
    }
    assert_eq!(
        DataRegistryKey::into_ident(EnchantmentKey::Sharpness).to_string(),
        "minecraft:sharpness"
    );

    let int = simdnbt::borrow::read_tag(&mut Cursor::new(&[3, 0, 0, 0, 1][..])).unwrap();
    assert_eq!(EnchantmentKey::from_nbt_tag(int.as_tag()), None);
}

#[cfg(feature = "serde")]
mod serde_names {
    use serde::{
        Deserialize,
        de::{
            IntoDeserializer,
            value::{
                BorrowedStrDeserializer, BytesDeserializer, Error, StrDeserializer,
                StringDeserializer, U32Deserializer,
            },
        },
    };

    use super::*;

    #[test]
    fn builtin_serializes_as_the_full_name() {
        assert_eq!(
            serde_json::to_string(&BlockKind::Stone).unwrap(),
            "\"minecraft:stone\""
        );
        for value in every::<ItemKind>() {
            assert_eq!(
                serde_json::to_value(value).unwrap(),
                serde_json::Value::String(value.to_str().to_owned())
            );
        }
    }

    #[test]
    fn builtin_deserializes_like_from_str() {
        for &(string, (namespace, path)) in IDENTIFIER_PARTS {
            let expected =
                (namespace == "minecraft" && path == "stone").then_some(BlockKind::Stone);
            let json = serde_json::to_string(string).unwrap();
            assert_eq!(
                serde_json::from_str::<BlockKind>(&json).ok(),
                expected,
                "{string:?}"
            );
            assert_eq!(
                serde_json::from_value::<BlockKind>(string.into()).ok(),
                expected,
                "{string:?}"
            );

            // each way a deserializer can hand over a string
            let str_de: StrDeserializer<Error> = string.into_deserializer();
            assert_eq!(BlockKind::deserialize(str_de).ok(), expected);
            let string_de: StringDeserializer<Error> = string.to_owned().into_deserializer();
            assert_eq!(BlockKind::deserialize(string_de).ok(), expected);
            let borrowed_de = BorrowedStrDeserializer::<Error>::new(string);
            assert_eq!(BlockKind::deserialize(borrowed_de).ok(), expected);
            let bytes_de = BytesDeserializer::<Error>::new(string.as_bytes());
            assert_eq!(BlockKind::deserialize(bytes_de).ok(), expected);
        }
        // an escape, which serde_json can't lend from its input
        assert_eq!(
            serde_json::from_str::<BlockKind>(r#""minecraft:st\u006fne""#).unwrap(),
            BlockKind::Stone
        );
    }

    #[test]
    fn builtin_deserialize_errors() {
        let unknown: StrDeserializer<Error> = "other:stone".into_deserializer();
        assert_eq!(
            BlockKind::deserialize(unknown).unwrap_err().to_string(),
            "\"other:stone\" is not a valid BlockKind"
        );
        let not_a_string: U32Deserializer<Error> = 1u32.into_deserializer();
        assert_eq!(
            BlockKind::deserialize(not_a_string)
                .unwrap_err()
                .to_string(),
            "invalid type: integer `1`, expected a string"
        );
        let not_utf8 = BytesDeserializer::<Error>::new(&[0xff, 0xfe]);
        assert_eq!(
            BlockKind::deserialize(not_utf8).unwrap_err().to_string(),
            "invalid value: byte array, expected a string"
        );
        // the name is rejected once serde_json has returned it, so the error
        // has no position
        assert_eq!(
            serde_json::from_str::<BlockKind>("\"nope\"")
                .unwrap_err()
                .to_string(),
            "\"nope\" is not a valid BlockKind"
        );
    }

    #[test]
    fn identifier_serializes_as_the_full_name() {
        for &(string, (namespace, path)) in IDENTIFIER_PARTS {
            let full = format!("{namespace}:{path}");
            let ident = Identifier::new(string);
            // serde_json writes a `collect_str` straight to its output, and a
            // `Value` is built through the default one
            assert_eq!(
                serde_json::to_string(&ident).unwrap(),
                serde_json::to_string(&full).unwrap()
            );
            assert_eq!(
                serde_json::to_value(&ident).unwrap(),
                serde_json::Value::String(full)
            );
        }
        // a path that JSON has to escape
        assert_eq!(
            serde_json::to_string(&Identifier::new("a\"b")).unwrap(),
            r#""minecraft:a\"b""#
        );
        assert_eq!(
            serde_json::to_string(&Identifier::new("x:a\"b")).unwrap(),
            r#""x:a\"b""#
        );
    }
}
