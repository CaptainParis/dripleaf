use azalea_brigadier::{context::StringRange, suggestion::Suggestion};

#[test]
fn apply_insertation_start() {
    let suggestion = Suggestion::new(StringRange::at(0), "And so I said: ");
    assert_eq!(
        suggestion.apply("Hello world!"),
        "And so I said: Hello world!"
    );
}

#[test]
fn apply_insertation_middle() {
    let suggestion = Suggestion::new(StringRange::at(6), "small ");
    assert_eq!(suggestion.apply("Hello world!"), "Hello small world!");
}

#[test]
fn apply_insertation_end() {
    let suggestion = Suggestion::new(StringRange::at(5), " world!");
    assert_eq!(suggestion.apply("Hello"), "Hello world!");
}

#[test]
fn apply_replacement_start() {
    let suggestion = Suggestion::new(StringRange::between(0, 5), "Goodbye");
    assert_eq!(suggestion.apply("Hello world!"), "Goodbye world!");
}

#[test]
fn apply_replacement_middle() {
    let suggestion = Suggestion::new(StringRange::between(6, 11), "Alex");
    assert_eq!(suggestion.apply("Hello world!"), "Hello Alex!");
}

#[test]
fn apply_replacement_end() {
    let suggestion = Suggestion::new(StringRange::between(6, 12), "Creeper!");
    assert_eq!(suggestion.apply("Hello world!"), "Hello Creeper!");
}

#[test]
fn apply_replacement_everything() {
    let suggestion = Suggestion::new(StringRange::between(0, 12), "Oh dear.");
    assert_eq!(suggestion.apply("Hello world!"), "Oh dear.");
}

#[test]
fn expand_unchanged() {
    let suggestion = Suggestion::new(StringRange::at(1), "oo");
    assert_eq!(suggestion.expand("f", StringRange::at(1)), suggestion);
}

#[test]
fn expand_left() {
    let suggestion = Suggestion::new(StringRange::at(1), "oo");
    assert_eq!(
        suggestion.expand("f", StringRange::between(0, 1)),
        Suggestion::new(StringRange::between(0, 1), "foo")
    );
}

#[test]
fn expand_right() {
    let suggestion = Suggestion::new(StringRange::at(0), "minecraft:");
    assert_eq!(
        suggestion.expand("fish", StringRange::between(0, 4)),
        Suggestion::new(StringRange::between(0, 4), "minecraft:fish")
    );
}

#[test]
fn expand_both() {
    let suggestion = Suggestion::new(StringRange::at(11), "minecraft:");
    assert_eq!(
        suggestion.expand("give Steve fish_block", StringRange::between(5, 21)),
        Suggestion::new(StringRange::between(5, 21), "Steve minecraft:fish_block")
    );
}

#[test]
fn expand_replacement() {
    let suggestion = Suggestion::new(StringRange::between(6, 11), "strangers");
    assert_eq!(
        suggestion.expand("Hello world!", StringRange::between(0, 12)),
        Suggestion::new(StringRange::between(0, 12), "Hello strangers!")
    );
}

/// The range of a suggestion from a server is not checked against the input.
/// One past the end of it, or inside a character, used to panic.
#[test]
fn apply_and_expand_with_a_range_that_does_not_fit_the_input() {
    let suggestion = Suggestion::new(StringRange::between(50, 60), "x");
    assert_eq!(suggestion.apply("Hello"), "Hellox");
    assert_eq!(
        suggestion
            .expand("Hello", StringRange::between(0, 100))
            .text(),
        "Hellox"
    );

    // "é" is bytes 1..3 of "héllo", so 2 is inside it
    let suggestion = Suggestion::new(StringRange::between(2, 2), "x");
    assert_eq!(suggestion.apply("héllo"), "hxéllo");
    assert_eq!(
        suggestion
            .expand("héllo", StringRange::between(0, 6))
            .text(),
        "hxéllo"
    );

    assert_eq!(StringRange::between(2, 100).get("héllo"), "éllo");
    assert_eq!(StringRange::between(9, 3).length(), 0);
}
