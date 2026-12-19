use azalea_brigadier::prelude::*;

/// `get_integer` used to unwrap the argument, and panicked for a name that the
/// command does not have.
#[test]
fn get_integer_of_a_missing_or_mistyped_argument_is_none() {
    let mut subject = CommandDispatcher::<()>::new();
    subject.register(
        literal("foo").then(argument("word", word()).executes(|ctx| {
            assert_eq!(get_integer(ctx, "missing"), None);
            assert_eq!(get_integer(ctx, "word"), None);
            1
        })),
    );
    assert_eq!(subject.execute("foo bar", ()).unwrap(), 1);
}
