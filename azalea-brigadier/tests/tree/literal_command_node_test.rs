use std::{
    collections::HashSet,
    hash::{BuildHasher, RandomState},
    sync::Arc,
};

use azalea_brigadier::{
    builder::literal_argument_builder::literal, command_dispatcher::CommandDispatcher,
    context::CommandContextBuilder, string_reader::StringReader, tree::CommandNode,
};

/// The literal `ab` is two bytes, and `aé` is three. Slicing the input by the
/// literal's length ended inside `é`, which panicked.
#[test]
fn parse_literal_that_ends_inside_a_character() {
    let subject = CommandDispatcher::<()>::new();
    let node: CommandNode<()> = literal("ab").build();

    let mut reader = StringReader::from("aé");
    let mut context = CommandContextBuilder::new(&subject, Arc::new(()), subject.root.clone(), 0);
    assert!(node.parse_with_context(&mut reader, &mut context).is_err());
    assert_eq!(reader.cursor(), 0);

    // a multi-byte literal still matches, alone and before a space
    let node: CommandNode<()> = literal("né").build();
    for input in ["né", "né x"] {
        let mut reader = StringReader::from(input);
        node.parse_with_context(&mut reader, &mut context).unwrap();
        assert_eq!(reader.cursor(), "né".len());
    }
    // and not as the start of a longer word
    let mut reader = StringReader::from("née");
    assert!(node.parse_with_context(&mut reader, &mut context).is_err());
    assert_eq!(reader.cursor(), 0);
}

/// Nodes that are equal must hash the same. The hash used to include the
/// address of a field of the node, so a clone never hashed like its original.
#[test]
fn equal_nodes_hash_the_same() {
    let node: CommandNode<()> = literal("foo")
        .then(literal("bar").executes(|_| 1))
        .executes(|_| 2)
        .build();
    let clone = node.clone();
    assert!(node == clone);

    let hasher = RandomState::new();
    assert_eq!(hasher.hash_one(&node), hasher.hash_one(&clone));

    let mut set = HashSet::new();
    set.insert(node);
    assert!(set.contains(&clone));
}

/// Two leaves with no command used to be equal whatever their names were.
#[test]
fn nodes_with_different_names_are_not_equal() {
    let foo: CommandNode<()> = literal("foo").build();
    let bar: CommandNode<()> = literal("bar").build();
    assert!(foo != bar);
    assert!(foo == literal("foo").build());

    // the same closure built twice is two commands
    let a: CommandNode<()> = literal("foo").executes(|_| 1).build();
    let b: CommandNode<()> = literal("foo").executes(|_| 1).build();
    assert!(a != b);
    assert!(a != foo);

    // so `get_path` finds the leaf that was asked for, not the first one
    let mut subject = CommandDispatcher::<()>::new();
    subject.register(literal("root").then_built(foo).then_built(bar.clone()));
    assert_eq!(subject.get_path(bar), vec!["root", "bar"]);
}
