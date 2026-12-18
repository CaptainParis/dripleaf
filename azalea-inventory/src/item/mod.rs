use azalea_registry::builtin::{DataComponentKind, ItemKind};

use crate::{
    ItemStack, ItemStackData, components::MaxStackSize, default_components::get_default_component,
};

pub mod consume_effect;

pub trait MaxStackSizeExt {
    /// Get the maximum stack size for this item.
    ///
    /// This is a signed integer to be consistent with the `count` field of
    /// [`ItemStackData`].
    ///
    /// [`ItemStackData`]: crate::ItemStackData
    fn max_stack_size(&self) -> i32;

    /// Whether this item can be stacked with other items.
    ///
    /// This is equivalent to `self.max_stack_size() > 1`.
    fn stackable(&self) -> bool {
        self.max_stack_size() > 1
    }
}

impl MaxStackSizeExt for ItemKind {
    fn max_stack_size(&self) -> i32 {
        get_default_component::<MaxStackSize>(*self).map_or(64, |s| s.count)
    }
}

impl MaxStackSizeExt for ItemStackData {
    fn max_stack_size(&self) -> i32 {
        if let Some(component) = self.component_patch.get::<MaxStackSize>() {
            return component.count;
        }
        if self
            .component_patch
            .iter()
            .any(|(kind, value)| kind == DataComponentKind::MaxStackSize && value.is_none())
        {
            return 1;
        }
        self.kind.max_stack_size()
    }
}

impl MaxStackSizeExt for ItemStack {
    fn max_stack_size(&self) -> i32 {
        self.as_present().map_or(1, MaxStackSizeExt::max_stack_size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_max_stack_size_uses_component_patch_then_item_default() {
        assert_eq!(ItemStack::new(ItemKind::Stone, 64).max_stack_size(), 64);
        assert_eq!(ItemStack::new(ItemKind::IronSword, 1).max_stack_size(), 1);

        let patched =
            ItemStack::new(ItemKind::Stone, 64).with_component(MaxStackSize { count: 16 });
        assert_eq!(patched.max_stack_size(), 16);

        let removed = ItemStack::new(ItemKind::Stone, 64).with_component::<MaxStackSize>(None);
        assert_eq!(removed.max_stack_size(), 1);
    }
}
