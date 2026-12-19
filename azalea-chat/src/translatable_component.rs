use std::{
    cell::Cell,
    fmt::{self, Display, Write},
};

use serde::{Deserialize, Serialize};

use crate::{FormattedText, base_component::BaseComponent, text_component::TextComponent};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum PrimitiveOrComponent {
    Boolean(bool),
    Short(i16),
    Integer(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    String(String),
    FormattedText(FormattedText),
}

#[cfg(feature = "simdnbt")]
impl simdnbt::ToNbtTag for PrimitiveOrComponent {
    fn to_nbt_tag(self) -> simdnbt::owned::NbtTag {
        match self {
            PrimitiveOrComponent::Boolean(value) => value.to_nbt_tag(),
            PrimitiveOrComponent::Short(value) => value.to_nbt_tag(),
            PrimitiveOrComponent::Integer(value) => value.to_nbt_tag(),
            PrimitiveOrComponent::Long(value) => value.to_nbt_tag(),
            PrimitiveOrComponent::Float(value) => value.to_nbt_tag(),
            PrimitiveOrComponent::Double(value) => value.to_nbt_tag(),
            PrimitiveOrComponent::String(value) => value.to_nbt_tag(),
            PrimitiveOrComponent::FormattedText(value) => value.to_vanilla_nbt_tag(),
        }
    }
}

/// A message whose content depends on the client's language.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TranslatableComponent {
    #[serde(flatten)]
    pub base: BaseComponent,
    #[serde(rename = "translate")]
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    #[serde(rename = "with")]
    pub args: Vec<PrimitiveOrComponent>,
}

#[cfg(feature = "simdnbt")]
impl simdnbt::Serialize for TranslatableComponent {
    fn to_compound(self) -> simdnbt::owned::NbtCompound {
        crate::component::component_compound(&FormattedText::Translatable(self))
    }
}

impl TranslatableComponent {
    pub fn new(key: String, args: Vec<PrimitiveOrComponent>) -> Self {
        Self {
            base: BaseComponent::new(),
            key,
            fallback: None,
            args,
        }
    }

    pub fn with_fallback(
        key: String,
        fallback: Option<String>,
        args: Vec<PrimitiveOrComponent>,
    ) -> Self {
        Self {
            base: BaseComponent::new(),
            key,
            fallback,
            args,
        }
    }

    /// Convert the key and args to a FormattedText.
    pub fn read(&self) -> Result<TextComponent, fmt::Error> {
        // One budget covers a whole render, which is this translation and every
        // one nested in its arguments. Once it is spent, no more translations
        // are read.
        let render = Render::enter();
        if !render.step() {
            return Ok(TextComponent::new(String::new()));
        }
        let template = azalea_language::get(&self.key).unwrap_or_else(|| {
            if let Some(fallback) = &self.fallback {
                fallback.as_str()
            } else {
                &self.key
            }
        });
        // decode the % things

        let mut matched = 0;

        // every time we get a char we add it to built_text, and we push it to
        // `arguments` and clear it when we add a new argument component
        let mut built_text = String::new();
        let mut components = Vec::new();
        // Each argument is rendered once, whether by `%s` or `%N$s`, and the
        // text it adds is charged to the render. Otherwise a template that
        // repeats an argument (`%1$s%s`), whose value repeats its own, renders
        // 2^depth or n^depth times.
        let mut rendered: Vec<Option<String>> = vec![None; self.args.len()];
        let mut added = 0usize;

        let mut chars = template.chars();
        while let Some(char) = chars.next() {
            if char != '%' {
                built_text.push(char);
                continue;
            }

            let mut chars_preview = chars.clone();
            let Some(char_after) = chars_preview.next() else {
                built_text.push('%');
                break;
            };
            match char_after {
                '%' => {
                    chars.next();

                    built_text.push('%');
                }
                's' => {
                    chars.next();

                    components.push(TextComponent::new(std::mem::take(&mut built_text)));
                    let arg = match (self.args.get(matched), rendered.get_mut(matched)) {
                        // A component renders once, from the cache, and is
                        // charged to the budget.
                        (Some(arg @ PrimitiveOrComponent::FormattedText(_)), Some(slot)) => {
                            TextComponent::new(
                                render.take(cached(slot, arg), &mut added).to_owned(),
                            )
                        }
                        (Some(arg), _) => TextComponent::from(arg.clone()),
                        (None, _) => TextComponent::new(String::new()),
                    };
                    components.push(arg);
                    matched += 1;
                }
                '0'..='9' => {
                    // `%N$s`, where N can have several digits (`%10$s`). An
                    // index too big for a usize names no argument.
                    let mut index = Some(0usize);
                    while let Some(d) = chars.clone().next().and_then(|c| c.to_digit(10)) {
                        chars.next();
                        index = index
                            .and_then(|i| i.checked_mul(10))
                            .and_then(|i| i.checked_add(d as usize));
                    }
                    // make sure the next two chars are $s
                    let Some('$') = chars.next() else {
                        return Err(fmt::Error);
                    };
                    let Some('s') = chars.next() else {
                        return Err(fmt::Error);
                    };
                    // `%0$s` names no argument, and `index - 1` would
                    // underflow.
                    let Some(i) = index.and_then(|i| i.checked_sub(1)) else {
                        continue;
                    };
                    let (Some(arg), Some(slot)) = (self.args.get(i), rendered.get_mut(i)) else {
                        continue;
                    };
                    built_text.push_str(render.take(cached(slot, arg), &mut added));
                }
                _ => {
                    built_text.push('%');
                }
            }
        }

        if components.is_empty() {
            return Ok(TextComponent::new(built_text));
        }

        components.push(TextComponent::new(built_text));

        let mut base = BaseComponent::new();
        base.siblings = components.into_iter().map(FormattedText::Text).collect();
        Ok(TextComponent {
            base,
            text: "".to_owned(),
        })
    }
}

/// The most text the arguments of one translation add. Past this, the rest is
/// dropped.
///
/// A server-made template that repeats an argument (`%1$s`, or `%1$s%s`),
/// whose value is itself such a translation, renders `n^depth` characters.
/// The cap is above any honest argument. The 60 000 characters of a 2 MB
/// packet through 255 levels of `[%s]` still render whole
/// (`display_of_deep_chains_is_linear`).
pub const MAX_TRANSLATED_LEN: usize = 256 * 1024;

/// The most argument text one render copies, nested translations included.
/// Past it, arguments add nothing more. The chain above copies about
/// 15.4 MB.
pub const MAX_RENDER_BYTES: usize = 24 * 1024 * 1024;

/// The most translations one render reads, nested ones included. Past it, no
/// argument is rendered and a translation reads as empty.
pub const MAX_TRANSLATIONS_READ: u32 = 4096;

#[derive(Clone, Copy)]
struct Budget {
    /// Renders in progress on this thread (nested `read`s).
    depth: u32,
    reads: u32,
    bytes: usize,
}

thread_local! {
    /// The budget of the render in progress on this thread. The outermost
    /// `read` sets it, and the ones nested in its arguments share it.
    static BUDGET: Cell<Budget> = const { Cell::new(Budget { depth: 0, reads: 0, bytes: 0 }) };
}

/// A guard for one render in progress. Dropping it ends the render, also on a
/// panic. The outermost one (a `read`, a `Display` or `to_custom_format`)
/// sets the budget, and the ones inside share it.
pub(crate) struct Render;

impl Render {
    pub(crate) fn enter() -> Render {
        BUDGET.with(|b| {
            let mut v = b.get();
            if v.depth == 0 {
                v.reads = MAX_TRANSLATIONS_READ;
                v.bytes = MAX_RENDER_BYTES;
            }
            v.depth += 1;
            b.set(v);
        });
        Render
    }

    /// Counts this read. Returns `false` once the reads of the render are
    /// spent.
    fn step(&self) -> bool {
        #[cfg(test)]
        READS.with(|r| r.set(r.get() + 1));
        BUDGET.with(|b| {
            let mut v = b.get();
            let ok = v.reads > 0;
            v.reads = v.reads.saturating_sub(1);
            b.set(v);
            ok
        })
    }

    /// As much of `s` as the cap of this translation (`added` so far) and the
    /// bytes left in the render allow. The result is charged to both.
    fn take<'a>(&self, s: &'a str, added: &mut usize) -> &'a str {
        BUDGET.with(|b| {
            let mut v = b.get();
            let end = floor_char(s, v.bytes.min(MAX_TRANSLATED_LEN.saturating_sub(*added)));
            v.bytes -= end;
            *added += end;
            b.set(v);
            // network-safe: `end` is at most the length, on a char boundary
            &s[..end]
        })
    }

    /// Whether the reads of the render are spent.
    fn spent() -> bool {
        BUDGET.with(|b| b.get().reads == 0)
    }
}

impl Drop for Render {
    fn drop(&mut self) {
        BUDGET.with(|b| {
            let mut v = b.get();
            v.depth = v.depth.saturating_sub(1);
            b.set(v);
        });
    }
}

#[cfg(test)]
thread_local! {
    /// Translations read on this thread, for the tests.
    static READS: Cell<u64> = const { Cell::new(0) };
}

/// The argument's text, rendered once into its slot (capped).
fn cached<'a>(slot: &'a mut Option<String>, arg: &PrimitiveOrComponent) -> &'a str {
    slot.get_or_insert_with(|| {
        if Render::spent() {
            return String::new();
        }
        let mut s = String::new();
        let _ = write!(s, "{arg}");
        truncate_at_char(&mut s, MAX_TRANSLATED_LEN);
        s
    })
}

/// The largest char boundary of `s` at or below `max`.
fn floor_char(s: &str, max: usize) -> usize {
    if max >= s.len() {
        return s.len();
    }
    (0..=max)
        .rev()
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(0)
}

fn truncate_at_char(s: &mut String, max: usize) {
    let end = floor_char(s, max);
    s.truncate(end);
}

impl Display for TranslatableComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // One render budget covers the translation and all its siblings.
        // Without it, each top-level sibling would get a fresh budget.
        let _render = Render::enter();
        // Write the translation, then each sibling and its siblings, in order.
        // This avoids `into_iter`, which clones every subtree once per level.
        match self.read() {
            Ok(c) => c.fmt(f)?,
            Err(_) => f.write_str(&self.key)?,
        }
        for sibling in &self.base.siblings {
            match sibling {
                FormattedText::Text(c) => c.fmt(f)?,
                FormattedText::Translatable(c) => match c.read() {
                    Ok(t) => {
                        t.fmt(f)?;
                        for s in &c.base.siblings {
                            s.fmt(f)?;
                        }
                    }
                    Err(_) => {
                        f.write_str(&c.key)?;
                        for s in &c.base.siblings {
                            s.fmt(f)?;
                        }
                    }
                },
                FormattedText::Keybind(_)
                | FormattedText::Score(_)
                | FormattedText::Selector(_)
                | FormattedText::Nbt(_) => sibling.fmt(f)?,
            }
        }
        Ok(())
    }
}

impl Display for PrimitiveOrComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        match self {
            PrimitiveOrComponent::Boolean(value) => write!(f, "{value}"),
            PrimitiveOrComponent::Short(value) => write!(f, "{value}"),
            PrimitiveOrComponent::Integer(value) => write!(f, "{value}"),
            PrimitiveOrComponent::Long(value) => write!(f, "{value}"),
            PrimitiveOrComponent::Float(value) => write!(f, "{value}"),
            PrimitiveOrComponent::Double(value) => write!(f, "{value}"),
            PrimitiveOrComponent::String(value) => write!(f, "{value}"),
            PrimitiveOrComponent::FormattedText(value) => write!(f, "{value}"),
        }
    }
}

impl From<PrimitiveOrComponent> for TextComponent {
    fn from(soc: PrimitiveOrComponent) -> Self {
        match soc {
            PrimitiveOrComponent::String(value) => TextComponent::new(value),
            PrimitiveOrComponent::Boolean(value) => TextComponent::new(value.to_string()),
            PrimitiveOrComponent::Short(value) => TextComponent::new(value.to_string()),
            PrimitiveOrComponent::Integer(value) => TextComponent::new(value.to_string()),
            PrimitiveOrComponent::Long(value) => TextComponent::new(value.to_string()),
            PrimitiveOrComponent::Float(value) => TextComponent::new(value.to_string()),
            PrimitiveOrComponent::Double(value) => TextComponent::new(value.to_string()),
            PrimitiveOrComponent::FormattedText(value) => TextComponent::new(value.to_string()),
        }
    }
}
impl From<&str> for TranslatableComponent {
    fn from(s: &str) -> Self {
        TranslatableComponent::new(s.to_owned(), vec![])
    }
}
impl From<TranslatableComponent> for FormattedText {
    fn from(c: TranslatableComponent) -> Self {
        FormattedText::Translatable(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_none() {
        let c = TranslatableComponent::new("translation.test.none".to_owned(), vec![]);
        assert_eq!(c.read().unwrap().to_string(), "Hello, world!".to_owned());
    }
    #[test]
    fn test_complex() {
        let c = TranslatableComponent::new(
            "translation.test.complex".to_owned(),
            vec![
                PrimitiveOrComponent::String("a".to_owned()),
                PrimitiveOrComponent::String("b".to_owned()),
                PrimitiveOrComponent::String("c".to_owned()),
                PrimitiveOrComponent::String("d".to_owned()),
            ],
        );
        // so true mojang
        assert_eq!(
            c.read().unwrap().to_string(),
            "Prefix, ab again b and a lastly c and also a again!".to_owned()
        );
    }
    #[test]
    fn test_escape() {
        let c = TranslatableComponent::new(
            "translation.test.escape".to_owned(),
            vec![
                PrimitiveOrComponent::String("a".to_owned()),
                PrimitiveOrComponent::String("b".to_owned()),
                PrimitiveOrComponent::String("c".to_owned()),
                PrimitiveOrComponent::String("d".to_owned()),
            ],
        );
        assert_eq!(c.read().unwrap().to_string(), "%s %a %%s %%b".to_owned());
    }
    #[test]
    fn test_invalid() {
        let c = TranslatableComponent::new(
            "translation.test.invalid".to_owned(),
            vec![
                PrimitiveOrComponent::String("a".to_owned()),
                PrimitiveOrComponent::String("b".to_owned()),
                PrimitiveOrComponent::String("c".to_owned()),
                PrimitiveOrComponent::String("d".to_owned()),
            ],
        );
        assert_eq!(c.read().unwrap().to_string(), "hi %".to_owned());
    }
    #[test]
    fn test_invalid2() {
        let c = TranslatableComponent::new(
            "translation.test.invalid2".to_owned(),
            vec![
                PrimitiveOrComponent::String("a".to_owned()),
                PrimitiveOrComponent::String("b".to_owned()),
                PrimitiveOrComponent::String("c".to_owned()),
                PrimitiveOrComponent::String("d".to_owned()),
            ],
        );
        assert_eq!(c.read().unwrap().to_string(), "hi %  s".to_owned());
    }

    #[test]
    fn test_undefined() {
        let c = TranslatableComponent::new(
            "translation.test.undefined".to_owned(),
            vec![PrimitiveOrComponent::String("a".to_owned())],
        );
        assert_eq!(
            c.read().unwrap().to_string(),
            "translation.test.undefined".to_owned()
        );
    }

    #[test]
    fn test_undefined_with_fallback() {
        let c = TranslatableComponent::with_fallback(
            "translation.test.undefined".to_owned(),
            Some("translation fallback: %s".to_owned()),
            vec![PrimitiveOrComponent::String("a".to_owned())],
        );
        assert_eq!(
            c.read().unwrap().to_string(),
            "translation fallback: a".to_owned()
        );
    }

    /// A positional argument repeated in a nested server-made template. The
    /// render is capped instead of `10 * 40^4` characters.
    #[test]
    fn a_repeated_positional_argument_renders_bounded() {
        let rep = "%1$s".repeat(40);
        let mut c = TranslatableComponent::new(
            rep.clone(),
            vec![PrimitiveOrComponent::String("0123456789".to_owned())],
        );
        for _ in 0..3 {
            c = TranslatableComponent::new(
                rep.clone(),
                vec![PrimitiveOrComponent::FormattedText(
                    FormattedText::Translatable(c),
                )],
            );
        }
        let t = std::time::Instant::now();
        let s = c.read().unwrap().to_string();
        assert!(s.len() <= MAX_TRANSLATED_LEN, "{} chars", s.len());
        assert!(s.starts_with("0123456789"));
        assert!(
            t.elapsed() < std::time::Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        assert!(c.to_string().len() <= MAX_TRANSLATED_LEN);
    }

    #[test]
    fn nested_error_argument_does_not_panic() {
        let c: FormattedText = serde_json::from_str(
            r#"{"translate":"%s","with":[{"text":"a","extra":[{"translate":"x","fallback":"%0r"}]}]}"#,
        )
        .unwrap();
        assert_eq!(c.to_string(), "a");
    }

    /// `%0$s` names no argument 0 and must not panic by underflowing `d - 1`.
    #[test]
    fn a_zero_positional_argument_does_not_panic() {
        let c = TranslatableComponent::new(
            "a %0$s b".to_owned(),
            vec![PrimitiveOrComponent::String("x".to_owned())],
        );
        let _ = c.read();
        let _ = c.to_string();
    }

    /// `%10$s` is argument 10. It used to be read as `%1`, which is not
    /// followed by `$s`, so the whole translation failed to read.
    #[test]
    fn a_positional_argument_can_have_several_digits() {
        let args = "abcdefghijkl"
            .chars()
            .map(|c| PrimitiveOrComponent::String(c.to_string()))
            .collect::<Vec<_>>();
        let c = TranslatableComponent::new("%10$s|%1$s|%12$s|%13$s|%010$s".to_owned(), args);
        assert_eq!(c.read().unwrap().to_string(), "j|a|l||j");

        // an index that overflows names no argument
        let c = TranslatableComponent::new(
            format!("a%{}$sb", "9".repeat(40)),
            vec![PrimitiveOrComponent::String("x".to_owned())],
        );
        assert_eq!(c.read().unwrap().to_string(), "ab");

        // digits that `$s` does not follow are still not a format
        let c = TranslatableComponent::new("%10d".to_owned(), vec![]);
        assert!(c.read().is_err());
        assert_eq!(c.to_string(), "%10d");
    }

    /// A chain of `depth` translations, each `template` with the one below
    /// as its only argument.
    fn chain(template: &str, depth: usize) -> TranslatableComponent {
        let mut c = TranslatableComponent::new(
            template.to_owned(),
            vec![PrimitiveOrComponent::String("x".to_owned())],
        );
        for _ in 0..depth {
            c = TranslatableComponent::new(
                template.to_owned(),
                vec![PrimitiveOrComponent::FormattedText(
                    FormattedText::Translatable(c),
                )],
            );
        }
        c
    }

    fn reads(f: impl FnOnce()) -> u64 {
        READS.with(|r| r.set(0));
        f();
        READS.with(|r| r.get())
    }

    /// `%s` reads argument 0 again after `%1$s`. Without the cache, each level
    /// renders its child twice, which is 2^depth reads for linear output that
    /// stays under the byte cap. Each argument must render once.
    #[test]
    fn a_positional_then_plain_argument_renders_each_level_once() {
        let c = chain("%1$s%s", 12);
        let n = reads(|| {
            let s = c.to_string();
            assert_eq!(s.len(), 1 << 13, "the text is still all there");
        });
        assert!(n <= 2 * 13, "{n} translations read");
    }

    /// A repeated positional argument renders once per translation, from the
    /// cache, not once per repeat.
    #[test]
    fn a_repeated_positional_argument_renders_once() {
        let c = chain("%1$s%1$s%1$s", 6);
        let n = reads(|| {
            let _ = c.to_string();
        });
        assert!(n <= 2 * 7, "{n} translations read");
    }

    /// Past `MAX_TRANSLATIONS_READ` a render adds nothing more, and the next
    /// render has its own budget.
    #[test]
    fn a_render_stops_at_its_read_budget() {
        // 9 distinct arguments per level, 5 levels: 9^5 translations
        let template: String = (1..=9).map(|i| format!("%{i}$s")).collect();
        let mut c = TranslatableComponent::new("x".to_owned(), vec![]);
        for _ in 0..5 {
            let arg = PrimitiveOrComponent::FormattedText(FormattedText::Translatable(c));
            c = TranslatableComponent::new(template.clone(), vec![arg; 9]);
        }
        let n = reads(|| {
            let _ = c.read();
        });
        assert!(
            n <= u64::from(MAX_TRANSLATIONS_READ) + 1,
            "{n} translations read"
        );
        assert_eq!(
            TranslatableComponent::new("translation.test.none".to_owned(), vec![])
                .read()
                .unwrap()
                .to_string(),
            "Hello, world!"
        );
    }

    /// The siblings of one text share its render budget. With a fresh budget
    /// per top-level sibling, a long message of heavy siblings would cost
    /// 4096 reads and its own bytes for each sibling.
    #[test]
    fn siblings_share_one_render_budget() {
        let template: String = (1..=9).map(|i| format!("%{i}$s")).collect();
        let mut c = TranslatableComponent::new("x".to_owned(), vec![]);
        for _ in 0..5 {
            let arg = PrimitiveOrComponent::FormattedText(FormattedText::Translatable(c));
            c = TranslatableComponent::new(template.clone(), vec![arg; 9]);
        }
        let mut text = crate::text_component::TextComponent::new("m");
        for _ in 0..3 {
            text.base
                .siblings
                .push(FormattedText::Translatable(c.clone()));
        }
        let text = FormattedText::Text(text);
        let n = reads(|| {
            let _ = text.to_string();
        });
        assert!(
            n <= u64::from(MAX_TRANSLATIONS_READ) + 3,
            "{n} translations read"
        );
        let n = reads(|| {
            let _ = text.to_custom_format(
                |_, _| (String::new(), String::new()),
                |s| s.to_owned(),
                |_| String::new(),
                &crate::style::Style::default(),
            );
        });
        assert!(
            n <= u64::from(MAX_TRANSLATIONS_READ) + 3,
            "{n} translations read (custom format)"
        );
    }
}
