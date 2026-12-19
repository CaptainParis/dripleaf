use std::{
    collections::BTreeMap,
    fmt::{self, Debug},
    hash::{Hash, Hasher},
    ptr,
    sync::Arc,
};

use parking_lot::RwLock;

use crate::{
    builder::{
        argument_builder::ArgumentBuilderType, literal_argument_builder::Literal,
        required_argument_builder::Argument,
    },
    context::{CommandContext, CommandContextBuilder, ParsedArgument, StringRange},
    errors::{BuiltInError, CommandSyntaxError},
    modifier::RedirectModifier,
    string_reader::StringReader,
    suggestion::{Suggestions, SuggestionsBuilder},
};

pub type Command<S, R> =
    Option<Arc<dyn Fn(&CommandContext<S, R>) -> Result<R, CommandSyntaxError> + Send + Sync>>;

/// An ArgumentBuilder that has been built.
#[non_exhaustive]
pub struct CommandNode<S, R = i32> {
    pub value: ArgumentBuilderType<S, R>,

    // this is a BTreeMap because children need to be ordered when getting
    // command suggestions
    pub children: BTreeMap<String, Arc<RwLock<CommandNode<S, R>>>>,

    pub command: Command<S, R>,
    pub requirement: Arc<dyn Fn(&S) -> bool + Send + Sync>,
    pub redirect: Option<Arc<RwLock<CommandNode<S, R>>>>,
    pub forks: bool,
    pub modifier: Option<Arc<RedirectModifier<S, R>>>,
}

impl<S, R> Clone for CommandNode<S, R> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            children: self.children.clone(),
            command: self.command.clone(),
            requirement: self.requirement.clone(),
            redirect: self.redirect.clone(),
            forks: self.forks,
            modifier: self.modifier.clone(),
        }
    }
}

impl<S, R> CommandNode<S, R> {
    /// Returns the value as a literal from this command node, assuming it's
    /// already been checked.
    ///
    /// # Panics
    ///
    /// Will panic if this node is not a literal. Consider using a match
    /// statement instead.
    pub fn literal(&self) -> &Literal {
        match self.value {
            ArgumentBuilderType::Literal(ref literal) => literal,
            _ => panic!("CommandNode::literal() called on non-literal node"),
        }
    }
    /// Returns the value as an argument from this command node, assuming it's
    /// already been checked.
    ///
    /// # Panics
    ///
    /// Will panic if this node is not an argument. Consider using a match
    /// statement instead.
    pub fn argument(&self) -> &Argument<S, R> {
        match self.value {
            ArgumentBuilderType::Argument(ref argument) => argument,
            _ => panic!("CommandNode::argument() called on non-argument node"),
        }
    }

    fn argument_children(&self) -> Vec<Arc<RwLock<CommandNode<S, R>>>> {
        self.children
            .values()
            .filter(|child| matches!(child.read().value, ArgumentBuilderType::Argument(_)))
            .cloned()
            .collect()
    }

    pub fn get_relevant_nodes(
        &self,
        input: &mut StringReader,
    ) -> Vec<Arc<RwLock<CommandNode<S, R>>>> {
        let has_literal = self
            .children
            .values()
            .any(|child| matches!(child.read().value, ArgumentBuilderType::Literal(_)));

        if !has_literal {
            self.argument_children()
        } else {
            let cursor = input.cursor();
            while input.can_read() && input.peek() != ' ' {
                input.skip();
            }
            let end = input.cursor();
            let literal = {
                let text = &input.string()[cursor..end];
                match self.children.get(text) {
                    Some(literal)
                        if matches!(literal.read().value, ArgumentBuilderType::Literal(_)) =>
                    {
                        Some(literal.clone())
                    }
                    _ => None,
                }
            };
            input.cursor = cursor;
            match literal {
                Some(literal) => vec![literal],
                None => self.argument_children(),
            }
        }
    }

    pub fn can_use(&self, source: &S) -> bool {
        (self.requirement)(source)
    }

    pub fn add_child(&mut self, node: &Arc<RwLock<CommandNode<S, R>>>) {
        let child = self.children.get(node.read().name());
        if let Some(child) = child {
            // We've found something to merge onto
            if let Some(command) = &node.read().command {
                child.write().command = Some(command.clone());
            }
            for grandchild in node.read().children.values() {
                child.write().add_child(grandchild);
            }
        } else {
            self.children
                .insert(node.read().name().to_owned(), node.clone());
        }
    }

    pub fn name(&self) -> &str {
        match &self.value {
            ArgumentBuilderType::Argument(argument) => &argument.name,
            ArgumentBuilderType::Literal(literal) => &literal.value,
        }
    }

    pub fn usage_text(&self) -> String {
        match &self.value {
            ArgumentBuilderType::Argument(argument) => format!("<{}>", argument.name),
            ArgumentBuilderType::Literal(literal) => literal.value.to_owned(),
        }
    }

    pub fn child(&self, name: &str) -> Option<Arc<RwLock<CommandNode<S, R>>>> {
        self.children.get(name).cloned()
    }

    pub fn parse_with_context(
        &self,
        reader: &mut StringReader,
        context_builder: &mut CommandContextBuilder<S, R>,
    ) -> Result<(), CommandSyntaxError> {
        match self.value {
            ArgumentBuilderType::Argument(ref argument) => {
                let start = reader.cursor();
                let result = argument.parse(reader)?;
                let parsed = ParsedArgument {
                    range: StringRange::between(start, reader.cursor()),
                    result,
                };

                context_builder.with_argument(&argument.name, parsed.clone());
                context_builder.with_node(Arc::new(RwLock::new(self.clone())), parsed.range);

                Ok(())
            }
            ArgumentBuilderType::Literal(ref literal) => {
                let start = reader.cursor();
                let end = self.parse(reader);

                if let Some(end) = end {
                    context_builder.with_node(
                        Arc::new(RwLock::new(self.clone())),
                        StringRange::between(start, end),
                    );
                    return Ok(());
                }

                Err(BuiltInError::LiteralIncorrect {
                    expected: literal.value.clone(),
                }
                .create_with_context(reader))
            }
        }
    }

    fn parse(&self, reader: &mut StringReader) -> Option<usize> {
        match self.value {
            ArgumentBuilderType::Argument(_) => {
                panic!("Can't parse argument.")
            }
            ArgumentBuilderType::Literal(ref literal) => {
                let start = reader.cursor();
                // Compare as a prefix instead of slicing `start..start + len`.
                // The input is untrusted, and a slice by the literal's byte
                // length can end inside a multi-byte character and panic.
                if reader.remaining().starts_with(literal.value.as_str()) {
                    let end = start + literal.value.len();
                    reader.cursor = end;
                    if !reader.can_read() || reader.peek() == ' ' {
                        return Some(end);
                    } else {
                        reader.cursor = start;
                    }
                }
            }
        }
        None
    }

    pub fn list_suggestions(
        &self,
        context: CommandContext<S, R>,
        builder: SuggestionsBuilder,
    ) -> Suggestions {
        match &self.value {
            ArgumentBuilderType::Literal(literal) => {
                if literal
                    .value
                    .to_lowercase()
                    .starts_with(builder.remaining_lowercase())
                {
                    builder.suggest(&literal.value).build()
                } else {
                    Suggestions::default()
                }
            }
            ArgumentBuilderType::Argument(argument) => argument.list_suggestions(context, builder),
        }
    }
}

impl<S, R> Debug for CommandNode<S, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandNode")
            // .field("value", &self.value)
            .field("children", &self.children)
            .field("command", &self.command.is_some())
            // .field("requirement", &self.requirement)
            .field("redirect", &self.redirect)
            .field("forks", &self.forks)
            // .field("modifier", &self.modifier)
            .finish()
    }
}

impl<S, R> Default for CommandNode<S, R> {
    fn default() -> Self {
        Self {
            value: ArgumentBuilderType::Literal(Literal::default()),

            children: BTreeMap::new(),

            command: None,
            requirement: Arc::new(|_| true),
            redirect: None,
            forks: false,
            modifier: None,
        }
    }
}

impl<S, R> CommandNode<S, R> {
    /// The address of the command this node runs, if any.
    ///
    /// A `dyn Fn` can't be compared, so two commands are the same when they
    /// are the same allocation. The vtable half of the pointer is dropped
    /// because it is not stable for one type across codegen units.
    fn command_addr(&self) -> Option<*const ()> {
        self.command.as_ref().map(|c| Arc::as_ptr(c).cast::<()>())
    }
}

// `Hash` and `PartialEq` must agree: nodes that compare equal have to hash the
// same. Both look at exactly the node's kind and name, the identity of each
// child and the identity of the command.
impl<S, R> Hash for CommandNode<S, R> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        matches!(self.value, ArgumentBuilderType::Literal(_)).hash(state);
        self.name().hash(state);
        // Children are hashed by identity, like `eq` compares them. Hashing
        // their contents would take a read lock on every descendant.
        self.children.len().hash(state);
        for (k, v) in &self.children {
            k.hash(state);
            ptr::hash(Arc::as_ptr(v), state);
        }
        self.command_addr().hash(state);
    }
}

impl<S, R> PartialEq for CommandNode<S, R> {
    fn eq(&self, other: &Self) -> bool {
        matches!(self.value, ArgumentBuilderType::Literal(_))
            == matches!(other.value, ArgumentBuilderType::Literal(_))
            && self.name() == other.name()
            && self.children.len() == other.children.len()
            && self
                .children
                .iter()
                .zip(&other.children)
                .all(|((k, v), (other_k, other_v))| k == other_k && Arc::ptr_eq(v, other_v))
            && self.command_addr() == other.command_addr()
    }
}
impl<S, R> Eq for CommandNode<S, R> {}
