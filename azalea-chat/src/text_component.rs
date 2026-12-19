use std::fmt::{self, Display};

use serde::{Serialize, Serializer, ser::SerializeMap};

use crate::{
    FormattedText,
    base_component::BaseComponent,
    style::{ChatFormatting, Style, TextColor},
};

/// A component that contains text that's the same in all locales.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextComponent {
    pub base: BaseComponent,
    pub text: String,
}
impl Serialize for TextComponent {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if self.base == BaseComponent::default() {
            return serializer.serialize_str(&self.text);
        }

        let mut state = serializer.serialize_map(None)?;
        state.serialize_entry("text", &self.text)?;

        self.base.serialize_map::<S>(&mut state)?;

        state.end()
    }
}

#[cfg(feature = "simdnbt")]
impl simdnbt::Serialize for TextComponent {
    fn to_compound(self) -> simdnbt::owned::NbtCompound {
        crate::component::component_compound(&FormattedText::Text(self))
    }
}

pub const LEGACY_FORMATTING_CODE_SYMBOL: char = '§';

/// Convert a legacy color code string into a FormattedText
/// Technically in Minecraft this is done when displaying the text, but AFAIK
/// it's the same as just doing it in TextComponent
pub fn legacy_color_code_to_text_component(legacy_color_code: &str) -> TextComponent {
    if legacy_color_code.is_empty() {
        return TextComponent::new("");
    }

    let mut components: Vec<TextComponent> = Vec::with_capacity(1);
    // iterate over legacy_color_code, if it starts with
    // LEGACY_COLOR_CODE_SYMBOL then read the next character and get the
    // style from that otherwise, add the character to the text

    let mut cur_component = TextComponent::new("");

    let mut chars = legacy_color_code.chars().peekable();
    while let Some(c) = chars.next() {
        if c == LEGACY_FORMATTING_CODE_SYMBOL {
            let Some(&formatting_code) = chars.peek() else {
                break;
            };
            if formatting_code == '#' {
                chars.next();
                // `§#RRGGBB` is a color only with exactly six hex digits after
                // it. Otherwise `#` is an unknown code, which is dropped like
                // any other, and what follows it is text.
                let Some(color) = take_hex_color(&mut chars) else {
                    continue;
                };
                if !cur_component.text.is_empty() {
                    components.push(TextComponent {
                        text: std::mem::take(&mut cur_component.text),
                        base: cur_component.base.clone(),
                    });
                }
                // like any legacy color, it turns the decorations off
                let style = cur_component.base.style_mut();
                style.reset_legacy_decorations();
                style.color = Some(color);
            } else if let Some(formatter) = ChatFormatting::from_code(formatting_code) {
                chars.next();
                if !cur_component.text.is_empty() || formatter == ChatFormatting::Reset {
                    components.push(TextComponent {
                        text: std::mem::take(&mut cur_component.text),
                        base: cur_component.base.clone(),
                    });
                };
                cur_component
                    .base
                    .style_mut()
                    .apply_legacy_formatting(&formatter);
            } else {
                chars.next();
            }
        } else {
            cur_component.text.push(c);
        };
    }

    components.push(cur_component);

    // create the final component by adding all of the components as siblings
    let mut final_component = TextComponent::new("");
    for component in components {
        final_component.base.siblings.push(component.get());
    }

    final_component
}

/// Takes the six hex digits of a `§#RRGGBB` color off `chars`. If the next six
/// characters are not all hex digits, this takes nothing and returns `None`.
fn take_hex_color(chars: &mut std::iter::Peekable<std::str::Chars>) -> Option<TextColor> {
    let mut digits = chars.clone();
    let mut value = 0;
    for _ in 0..6 {
        value = value * 16 + digits.next()?.to_digit(16)?;
    }
    *chars = digits;
    Some(TextColor::from_rgb(value))
}

impl TextComponent {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        // if it contains a LEGACY_FORMATTING_CODE_SYMBOL, format it
        if text.contains(LEGACY_FORMATTING_CODE_SYMBOL) {
            legacy_color_code_to_text_component(&text)
        } else {
            Self {
                base: BaseComponent::new(),
                text,
            }
        }
    }

    fn get(self) -> FormattedText {
        FormattedText::Text(self)
    }
    pub fn with_style(mut self, style: Style) -> Self {
        self.base.set_style(style);
        self
    }
}

impl Display for TextComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // One render budget covers the text and all its siblings.
        let _render = crate::translatable_component::Render::enter();
        // Write the text, then each sibling and its siblings, in order. This
        // avoids `into_iter`, which clones every subtree once per level.
        f.write_str(&self.text)?;
        for sibling in &self.base.siblings {
            match sibling {
                FormattedText::Text(c) => c.fmt(f)?,
                FormattedText::Translatable(c) => {
                    c.read()?.fmt(f)?;
                    for s in &c.base.siblings {
                        s.fmt(f)?;
                    }
                }
                FormattedText::Keybind(_)
                | FormattedText::Score(_)
                | FormattedText::Selector(_)
                | FormattedText::Nbt(_) => sibling.fmt(f)?,
            }
        }
        Ok(())
    }
}

impl From<TextComponent> for FormattedText {
    fn from(c: TextComponent) -> Self {
        FormattedText::Text(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Ansi;

    /// The opening tag of the span of text in a legacy color. The color code
    /// turned the decorations off.
    fn plain_span(color: &str) -> String {
        format!(
            "<span style=\"color:{color};font-weight:normal;font-style:normal;text-decoration:none;\">"
        )
    }

    #[test]
    fn test_hypixel_motd_ansi() {
        let component =
            TextComponent::new("§aHypixel Network  §c[1.8-1.18]\n§b§lHAPPY HOLIDAYS".to_owned())
                .get();
        assert_eq!(
            component.to_ansi(),
            format!(
                "{GREEN}Hypixel Network  {RED}[1.8-1.18]\n{BOLD}{AQUA}HAPPY HOLIDAYS{RESET}",
                GREEN = Ansi::rgb(ChatFormatting::Green.color().unwrap()),
                RED = Ansi::rgb(ChatFormatting::Red.color().unwrap()),
                AQUA = Ansi::rgb(ChatFormatting::Aqua.color().unwrap()),
                BOLD = Ansi::BOLD,
                RESET = Ansi::RESET
            )
        );
    }

    #[test]
    fn test_hypixel_motd_html() {
        let component =
            TextComponent::new("§aHypixel Network  §c[1.8-1.18]\n§b§lHAPPY HOLIDAYS".to_owned())
                .get();

        assert_eq!(
            component.to_html(),
            format!(
                "{GREEN}Hypixel Network  {END_SPAN}{RED}[1.8-1.18]<br>{END_SPAN}{BOLD_AQUA}HAPPY HOLIDAYS{END_SPAN}",
                END_SPAN = "</span>",
                GREEN = plain_span("#55FF55"),
                RED = plain_span("#FF5555"),
                BOLD_AQUA = "<span style=\"color:#55FFFF;font-weight:bold;font-style:normal;text-decoration:none;\">",
            )
        );
    }

    #[test]
    fn test_xss_html() {
        let component = TextComponent::new("§a<b>&\n§b</b>".to_owned()).get();

        assert_eq!(
            component.to_html(),
            format!(
                "{GREEN}&lt;b&gt;&amp;<br>{END_SPAN}{AQUA}&lt;/b&gt;{END_SPAN}",
                END_SPAN = "</span>",
                GREEN = plain_span("#55FF55"),
                AQUA = plain_span("#55FFFF"),
            )
        );
    }

    #[test]
    fn test_legacy_color_code_to_component() {
        let component = TextComponent::new("§lHello §r§1w§2o§3r§4l§5d".to_owned()).get();
        assert_eq!(
            component.to_ansi(),
            format!(
                "{BOLD}{WHITE}Hello {RESET}{DARK_BLUE}w{DARK_GREEN}o{DARK_AQUA}r{DARK_RED}l{DARK_PURPLE}d{RESET}",
                BOLD = Ansi::BOLD,
                WHITE = Ansi::rgb(ChatFormatting::White.color().unwrap()),
                RESET = Ansi::RESET,
                DARK_BLUE = Ansi::rgb(ChatFormatting::DarkBlue.color().unwrap()),
                DARK_GREEN = Ansi::rgb(ChatFormatting::DarkGreen.color().unwrap()),
                DARK_AQUA = Ansi::rgb(ChatFormatting::DarkAqua.color().unwrap()),
                DARK_RED = Ansi::rgb(ChatFormatting::DarkRed.color().unwrap()),
                DARK_PURPLE = Ansi::rgb(ChatFormatting::DarkPurple.color().unwrap())
            )
        );
    }

    #[test]
    fn test_legacy_color_code_with_rgb() {
        let component = TextComponent::new("§#Ff0000This is a test message".to_owned()).get();
        assert_eq!(
            component.to_ansi(),
            format!(
                "{RED}This is a test message{RESET}",
                RED = Ansi::rgb(0xff0000),
                RESET = Ansi::RESET
            )
        );
    }

    #[test]
    fn test_serialize_to_json() {
        let component = TextComponent::new("Hello §aworld".to_owned()).get();
        assert_eq!(
            serde_json::to_string(&component).unwrap(),
            "{\"text\":\"\",\"extra\":[\"Hello \",{\"text\":\"world\",\"color\":\"#55FF55\",\"bold\":false,\"italic\":false,\"underlined\":false,\"strikethrough\":false,\"obfuscated\":false}]}"
        );
    }

    /// A legacy color code turns the decorations off, like vanilla
    /// `Style.applyLegacyFormat`. `§l§cx` used to be bold.
    #[test]
    fn legacy_color_code_resets_decorations() {
        let red = Ansi::rgb(ChatFormatting::Red.color().unwrap());
        let reset = Ansi::RESET;
        let bold = Ansi::BOLD;

        let component = TextComponent::new("§l§n§cx").get();
        assert_eq!(component.to_ansi(), format!("{red}x{reset}"));

        // a decoration after the color stays
        let component = TextComponent::new("§c§lx").get();
        assert_eq!(component.to_ansi(), format!("{bold}{red}x{reset}"));

        // the color of the second part also ends the bold of the first
        let component = TextComponent::new("§c§la§cb").get();
        assert_eq!(
            component.to_ansi(),
            format!("{bold}{red}a{reset}{red}b{reset}")
        );

        // a `§#RRGGBB` color resets them like any other color
        let component = TextComponent::new("§l§#ff0000x").get();
        assert_eq!(
            component.to_ansi(),
            format!("{}x{reset}", Ansi::rgb(0xff0000))
        );
    }

    /// The decorations are turned off, not unset, so they are also off under
    /// a parent that has them on.
    #[test]
    fn legacy_color_code_resets_the_decorations_of_a_parent() {
        use serde::Deserialize;

        let component = FormattedText::deserialize(&serde_json::json!({
            "text": "a§cb",
            "bold": true,
        }))
        .unwrap();
        assert_eq!(
            component.to_ansi(),
            format!(
                "{BOLD}{WHITE}a{RESET}{RED}b{RESET}",
                BOLD = Ansi::BOLD,
                WHITE = Ansi::rgb(ChatFormatting::White.color().unwrap()),
                RED = Ansi::rgb(ChatFormatting::Red.color().unwrap()),
                RESET = Ansi::RESET,
            )
        );
    }

    /// Vanilla `ChatFormatting.getByCode` lowercases the code.
    #[test]
    fn legacy_codes_are_case_insensitive() {
        let component = TextComponent::new("§Cred §Lbold§R plain").get();
        assert_eq!(component.to_string(), "red bold plain");
        assert_eq!(
            component.to_ansi(),
            format!(
                "{RED}red {BOLD}bold{RESET}{WHITE} plain{RESET}",
                RED = Ansi::rgb(ChatFormatting::Red.color().unwrap()),
                BOLD = Ansi::BOLD,
                WHITE = Ansi::rgb(ChatFormatting::White.color().unwrap()),
                RESET = Ansi::RESET,
            )
        );
    }

    /// `§#` is a color only with exactly six hex digits. It used to take the
    /// next six characters whatever they were, and to take fewer at the end
    /// of the text or a sign as a digit.
    #[test]
    fn legacy_hex_color_must_be_six_hex_digits() {
        for (text, plain) in [
            ("§#12345Gtext", "12345Gtext"),
            ("§#+12345text", "+12345text"),
            ("§#ff", "ff"),
            ("§#fftext", "fftext"),
            ("§#ｆｆ0000text", "ｆｆ0000text"),
            ("§#", ""),
        ] {
            let component = TextComponent::new(text).get();
            assert_eq!(component.to_string(), plain, "{text:?}");
            assert_eq!(
                component.to_ansi(),
                if plain.is_empty() {
                    String::new()
                } else {
                    format!(
                        "{WHITE}{plain}{RESET}",
                        WHITE = Ansi::rgb(ChatFormatting::White.color().unwrap()),
                        RESET = Ansi::RESET,
                    )
                },
                "{text:?} has no color of its own"
            );
        }

        let component = TextComponent::new("a§#00fF7fb§#000000c").get();
        assert_eq!(component.to_string(), "abc");
        assert_eq!(
            component.to_ansi(),
            format!(
                "{WHITE}a{GREEN}b{BLACK}c{RESET}",
                WHITE = Ansi::rgb(ChatFormatting::White.color().unwrap()),
                GREEN = Ansi::rgb(0x00ff7f),
                BLACK = Ansi::rgb(0),
                RESET = Ansi::RESET,
            )
        );
    }
}
