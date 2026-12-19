use azalea_brigadier::prelude::*;

/// `get_string` used to unwrap the argument, and panicked for a name that the
/// command does not have.
#[test]
fn get_string_of_a_missing_or_mistyped_argument_is_none() {
    let mut subject = CommandDispatcher::<()>::new();
    subject.register(
        literal("foo").then(argument("number", integer()).executes(|ctx| {
            assert_eq!(get_string(ctx, "missing"), None);
            assert_eq!(get_string(ctx, "number"), None);
            assert_eq!(get_integer(ctx, "number"), Some(5));
            1
        })),
    );
    assert_eq!(subject.execute("foo 5", ()).unwrap(), 1);
}
