use azalea_brigadier::prelude::*;

/// `get_double` used to unwrap the argument, and panicked for a name that the
/// command does not have.
#[test]
fn get_double_of_a_missing_or_mistyped_argument_is_none() {
    let mut subject = CommandDispatcher::<()>::new();
    subject.register(
        literal("foo").then(argument("word", word()).executes(|ctx| {
            assert_eq!(get_double(ctx, "missing"), None);
            assert_eq!(get_double(ctx, "word"), None);
            1
        })),
    );
    assert_eq!(subject.execute("foo bar", ()).unwrap(), 1);
}
