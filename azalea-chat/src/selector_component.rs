use std::fmt::{self, Display};

use serde::{Serialize, Serializer, ser::SerializeMap};

use crate::{FormattedText, base_component::BaseComponent, component::fmt_with_siblings};

/// A component that shows the names of the entities an entity selector (like
/// `@a[distance=..5]`) finds.
///
/// The server replaces it with the names before sending it, so a client only
/// gets one that the server left unresolved, and vanilla shows that as the
/// selector itself.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectorComponent {
    pub base: BaseComponent,
    /// The entity selector. Azalea does not check that it is a valid one.
    pub selector: String,
    /// What goes between the names. Vanilla uses a gray `, ` if this is
    /// `None`.
    pub separator: Option<Box<FormattedText>>,
}

impl SelectorComponent {
    pub fn new(selector: impl Into<String>, separator: Option<FormattedText>) -> Self {
        Self {
            base: BaseComponent::new(),
            selector: selector.into(),
            separator: separator.map(Box::new),
        }
    }
}

impl Serialize for SelectorComponent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_map(None)?;
        state.serialize_entry("selector", &self.selector)?;
        if let Some(separator) = &self.separator {
            state.serialize_entry("separator", separator)?;
        }
        self.base.serialize_map::<S>(&mut state)?;
        state.end()
    }
}

#[cfg(feature = "simdnbt")]
impl simdnbt::Serialize for SelectorComponent {
    fn to_compound(self) -> simdnbt::owned::NbtCompound {
        crate::component::component_compound(&FormattedText::Selector(self))
    }
}

impl Display for SelectorComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_with_siblings(f, &self.selector, &self.base)
    }
}

impl From<SelectorComponent> for FormattedText {
    fn from(c: SelectorComponent) -> Self {
        FormattedText::Selector(c)
    }
}
