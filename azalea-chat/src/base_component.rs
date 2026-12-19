use std::fmt;

use serde::{Serialize, ser::SerializeMap};

use crate::{FormattedText, style::Style};

#[derive(Clone)]
pub struct BaseComponent {
    /// Components in the "extra" field.
    pub siblings: Vec<FormattedText>,
    /// `None` is a style that sets nothing, which most components have. They
    /// allocate nothing for it.
    ///
    /// `Some` of a style that sets nothing means the same as `None`. That is
    /// what [`Self::style_mut`] leaves when nothing is then set, so
    /// `PartialEq`, `Debug` and the serializers all read the style through
    /// [`Self::style`].
    style: Option<Box<Style>>,
}

impl PartialEq for BaseComponent {
    fn eq(&self, other: &Self) -> bool {
        self.siblings == other.siblings && self.style() == other.style()
    }
}

impl fmt::Debug for BaseComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BaseComponent")
            .field("siblings", &self.siblings)
            .field("style", self.style())
            .finish()
    }
}

impl BaseComponent {
    pub fn serialize_map<S>(&self, state: &mut S::SerializeMap) -> Result<(), S::Error>
    where
        S: serde::Serializer,
    {
        if !self.siblings.is_empty() {
            state.serialize_entry("extra", &self.siblings)?;
        }
        self.style().serialize_map::<S>(state)?;
        Ok(())
    }
}
impl Serialize for BaseComponent {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut state = serializer.serialize_map(None)?;
        self.serialize_map::<S>(&mut state)?;
        state.end()
    }
}

impl BaseComponent {
    pub fn new() -> Self {
        Self {
            siblings: Vec::new(),
            style: None,
        }
    }
    pub fn with_style(mut self, style: Style) -> Self {
        self.set_style(style);
        self
    }

    /// The style of this component. For a component with no style of its
    /// own, this is a style that sets nothing.
    pub fn style(&self) -> &Style {
        static UNSTYLED: Style = Style::empty();
        self.style.as_deref().unwrap_or(&UNSTYLED)
    }

    /// The style of this component, to change it. This allocates the style
    /// if the component had none of its own.
    pub fn style_mut(&mut self) -> &mut Style {
        self.style.get_or_insert_default()
    }

    /// Replaces the style of this component. A style that sets nothing is
    /// not stored, so it allocates nothing.
    pub fn set_style(&mut self, style: Style) {
        self.style = if style.is_unstyled() {
            None
        } else {
            Some(Box::new(style))
        };
    }
}

#[cfg(feature = "simdnbt")]
impl simdnbt::Serialize for BaseComponent {
    fn to_compound(self) -> simdnbt::owned::NbtCompound {
        let mut compound = simdnbt::owned::NbtCompound::new();
        if !self.siblings.is_empty() {
            compound.insert(
                "extra",
                simdnbt::owned::NbtList::from(
                    self.siblings
                        .into_iter()
                        .map(|component| component.to_compound())
                        .collect::<Vec<_>>(),
                ),
            );
        }
        if let Some(style) = self.style {
            compound.extend(style.to_compound());
        }
        compound
    }
}

impl Default for BaseComponent {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    use super::*;
    use crate::text_component::TextComponent;

    /// Text with this base.
    fn text(base: &BaseComponent) -> FormattedText {
        FormattedText::Text(TextComponent {
            base: base.clone(),
            text: "a".to_owned(),
        })
    }

    /// A component with no stored style and one with a stored style that
    /// sets nothing are equal, and are written the same.
    #[test]
    fn a_stored_style_that_sets_nothing_is_no_style() {
        let none = BaseComponent::new();
        let mut some = BaseComponent::new();
        some.style_mut();
        assert!(none.style.is_none());
        assert!(some.style.is_some());

        assert_eq!(none, some);
        assert_eq!(text(&none), text(&some));
        assert_eq!(format!("{none:?}"), format!("{some:?}"));
        for base in [&none, &some] {
            assert_eq!(serde_json::to_string(base).unwrap(), "{}");
            // text with no style and no siblings is a plain string
            assert_eq!(serde_json::to_string(&text(base)).unwrap(), "\"a\"");
        }
        #[cfg(feature = "simdnbt")]
        {
            use simdnbt::{Serialize, owned::NbtTag};

            for base in [&none, &some] {
                assert_eq!(text(base).to_vanilla_nbt_tag(), NbtTag::String("a".into()));
                assert!(base.clone().to_compound().is_empty());
            }
            assert_eq!(text(&none).to_compound(), text(&some).to_compound());
        }

        // a style that sets something is another component
        let mut bold = BaseComponent::new();
        bold.style_mut().bold = Some(true);
        assert_ne!(none, bold);
        assert_ne!(some, bold);
        assert_eq!(
            bold,
            BaseComponent::new().with_style(Style::new().bold(true))
        );
        assert_ne!(format!("{none:?}"), format!("{bold:?}"));
    }

    #[test]
    fn a_style_is_stored_only_when_it_sets_something() {
        let mut base = BaseComponent::new();
        assert_eq!(*base.style(), Style::default());
        // reading it stored nothing
        assert!(base.style.is_none());

        base.set_style(Style::default());
        assert!(base.style.is_none());
        assert!(
            BaseComponent::new()
                .with_style(Style::new())
                .style
                .is_none()
        );

        base.set_style(Style::new().bold(true));
        base.style_mut().italic = Some(false);
        assert_eq!(*base.style(), Style::new().bold(true).italic(false));

        base.set_style(Style::default());
        assert!(base.style.is_none());
    }

    /// Whether each component of the tree has a stored style, parents before
    /// their siblings.
    fn stored_styles(component: &FormattedText, out: &mut Vec<bool>) {
        let base = component.get_base();
        out.push(base.style.is_some());
        for sibling in &base.siblings {
            stored_styles(sibling, out);
        }
    }

    #[test]
    fn json_without_style_keys_stores_no_style() {
        let json = json!({
            "text": "a",
            "not_a_style_key": true,
            "extra": [
                "b",
                {"text": "c", "extra": [{"translate": "a.key", "with": ["d"]}]},
                {"text": "e", "italic": false},
                {"keybind": "key.jump"},
                {"selector": "@a", "insertion": "f"},
                [{"text": "g"}, "h"]
            ]
        });
        let component = FormattedText::deserialize(&json).unwrap();
        let mut stored = Vec::new();
        stored_styles(&component, &mut stored);
        assert_eq!(
            stored,
            [false, false, false, false, true, false, true, false, false]
        );
        // and it is written back with the same style keys
        let written = serde_json::to_value(&component).unwrap();
        assert_eq!(
            written,
            json!({
                "text": "a",
                "extra": [
                    "b",
                    {"text": "c", "extra": [{"translate": "a.key", "with": ["d"]}]},
                    {"text": "e", "italic": false},
                    {"keybind": "key.jump"},
                    {"selector": "@a", "insertion": "f"},
                    {"text": "g", "extra": ["h"]}
                ]
            })
        );
    }

    #[cfg(all(feature = "azalea-buf", feature = "simdnbt"))]
    #[test]
    fn nbt_without_style_keys_stores_no_style() {
        use std::io::Cursor;

        use azalea_buf::AzBuf;
        use simdnbt::owned::{NbtCompound, NbtList};

        let compound = |key: &str, value: &str| {
            let mut compound = NbtCompound::new();
            compound.insert(key, value);
            compound
        };
        let mut styled = compound("text", "c");
        styled.insert("italic", false);
        let mut translated = compound("translate", "a.key");
        translated.insert("with", NbtList::from(vec![compound("text", "d")]));
        let mut root = compound("text", "a");
        root.insert(
            "extra",
            NbtList::from(vec![
                compound("text", "b"),
                styled,
                translated,
                compound("keybind", "key.jump"),
            ]),
        );
        let mut wire = vec![10];
        root.write(&mut wire);

        let component = FormattedText::azalea_read(&mut Cursor::new(&wire[..])).unwrap();
        let mut stored = Vec::new();
        stored_styles(&component, &mut stored);
        assert_eq!(stored, [false, false, true, false, false]);

        // a string tag, which is how text with no style is written
        let mut wire = Vec::new();
        FormattedText::from("plain")
            .azalea_write(&mut wire)
            .unwrap();
        let component = FormattedText::azalea_read(&mut Cursor::new(&wire[..])).unwrap();
        assert!(component.get_base().style.is_none());
    }
}
