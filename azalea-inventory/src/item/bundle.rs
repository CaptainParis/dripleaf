//! What a bundle holds and how items go in and out of it, like 1.21.4's
//! `BundleContents.Mutable`.

use crate::{
    ItemStack, ItemStackData,
    components::{Bees, BundleContents},
    item::MaxStackSizeExt,
    operations::can_fit_inside_container_items,
};

/// The contents of a bundle item (1.21.4 `BundleItem`): `None` for an item that
/// isn't one of the bundles, or a bundle whose `bundle_contents` component was
/// removed.
pub fn bundle_contents(item: &ItemStackData) -> Option<BundleContents> {
    if !azalea_registry::tags::items::BUNDLES.contains(&item.kind) {
        return None;
    }
    item.get_component::<BundleContents>()
        .map(|contents| contents.into_owned())
}

impl BundleContents {
    /// How many of the item still fit in this bundle (1.21.4
    /// `BundleContents.Mutable.getMaxAmountToAdd`, and
    /// `BundleContents.canItemBeInBundle`: none of an item that can't be in a
    /// bundle at all, like a shulker box).
    ///
    /// A bundle is full at a weight of 1. One item weighs 1 over its maximum
    /// stack size, a bundle weighs 1/16 plus what's in it, and a beehive with
    /// bees in it weighs 1.
    pub fn max_amount_to_add(&self, item: &ItemStackData) -> i32 {
        if item.is_empty() || !can_fit_inside_container_items(item.kind) {
            return 0;
        }
        let (Some(weight), Some(item_weight)) = (content_weight(&self.items), weight_of(item))
        else {
            // vanilla refuses a bundle whose weight doesn't fit in its
            // fractions ("Excessive total bundle weight")
            return 0;
        };
        let Some(room) = Weight::ONE.checked_sub(weight) else {
            return 0;
        };
        room.div_floor(item_weight)
            .map_or(0, |n| i32::try_from(n).unwrap_or(i32::MAX))
    }

    /// Put as much of the stack as fits into this bundle, at the front
    /// (1.21.4 `BundleContents.Mutable.tryInsert`). What doesn't fit stays in
    /// `stack`.
    ///
    /// Returns how many items went in.
    pub fn try_insert(&mut self, stack: &mut ItemStack) -> i32 {
        let ItemStack::Present(item) = stack else {
            return 0;
        };
        let count = item.count.min(self.max_amount_to_add(item));
        if count <= 0 {
            return 0;
        }

        // a stackable item joins the stack of it that's already here
        let existing = item
            .stackable()
            .then(|| {
                self.items.iter().position(|other| {
                    other
                        .as_present()
                        .is_some_and(|other| other.is_same_item_and_components(item))
                })
            })
            .flatten();
        let mut inserted = item.split(count as u32);
        if let Some(existing) = existing {
            // network-safe: `position` found this index in the same list
            let existing = self.items.remove(existing);
            inserted.count = inserted.count.saturating_add(existing.count());
        }
        self.items.insert(0, inserted.into());
        stack.update_empty();
        count
    }

    /// Take a stack out of this bundle: the one at `selected` (the index that
    /// the player picked in the bundle's tooltip), or the first one if there's
    /// no such index (1.21.4 `BundleContents.Mutable.removeOne`).
    pub fn remove_one(&mut self, selected: Option<usize>) -> Option<ItemStack> {
        if self.items.is_empty() {
            return None;
        }
        let index = selected.filter(|&i| i < self.items.len()).unwrap_or(0);
        // network-safe: the list isn't empty, and the index is in it or 0
        Some(self.items.remove(index))
    }
}

/// A non-negative fraction in lowest terms, for the weight of a bundle's
/// contents. Vanilla uses exact fractions too, since a stack size like 16
/// doesn't divide 64 only by luck (a component can make it 99).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Weight {
    numerator: u128,
    denominator: u128,
}

impl Weight {
    const ZERO: Self = Self {
        numerator: 0,
        denominator: 1,
    };
    const ONE: Self = Self {
        numerator: 1,
        denominator: 1,
    };
    /// 1.21.4 `BundleContents.BUNDLE_IN_BUNDLE_WEIGHT`
    const BUNDLE_IN_BUNDLE: Self = Self {
        numerator: 1,
        denominator: 16,
    };

    /// `None` if the denominator is 0.
    fn new(numerator: u128, denominator: u128) -> Option<Self> {
        if denominator == 0 {
            return None;
        }
        // gcd(_, nonzero) is nonzero, so these always divide
        let divisor = gcd(numerator, denominator);
        Some(Self {
            numerator: numerator.checked_div(divisor)?,
            denominator: denominator.checked_div(divisor)?,
        })
    }

    fn checked_add(self, other: Self) -> Option<Self> {
        let numerator = self
            .numerator
            .checked_mul(other.denominator)?
            .checked_add(other.numerator.checked_mul(self.denominator)?)?;
        Self::new(numerator, self.denominator.checked_mul(other.denominator)?)
    }

    /// `None` if `other` is more than `self`.
    fn checked_sub(self, other: Self) -> Option<Self> {
        let numerator = self
            .numerator
            .checked_mul(other.denominator)?
            .checked_sub(other.numerator.checked_mul(self.denominator)?)?;
        Self::new(numerator, self.denominator.checked_mul(other.denominator)?)
    }

    fn checked_mul(self, times: u128) -> Option<Self> {
        Self::new(self.numerator.checked_mul(times)?, self.denominator)
    }

    /// How many times `other` fits in `self`, rounded down.
    fn div_floor(self, other: Self) -> Option<u128> {
        self.numerator
            .checked_mul(other.denominator)?
            .checked_div(self.denominator.checked_mul(other.numerator)?)
    }
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        // network-safe: the loop runs only while b isn't 0
        (a, b) = (b, a % b);
    }
    a
}

/// 1.21.4 `BundleContents.getWeight`: the weight of one item of the stack.
/// `None` if it can't be a fraction (a maximum stack size below 1, or a
/// weight too large to compute).
fn weight_of(item: &ItemStackData) -> Option<Weight> {
    if let Some(contents) = item.get_component::<BundleContents>() {
        return Weight::BUNDLE_IN_BUNDLE.checked_add(content_weight(&contents.items)?);
    }
    if item
        .get_component::<Bees>()
        .is_some_and(|bees| !bees.occupants.is_empty())
    {
        return Some(Weight::ONE);
    }
    Weight::new(1, u128::try_from(item.max_stack_size()).ok()?)
}

/// 1.21.4 `BundleContents.computeContentWeight`
fn content_weight(items: &[ItemStack]) -> Option<Weight> {
    items
        .iter()
        .filter_map(ItemStack::as_present)
        .filter(|item| !item.is_empty())
        .try_fold(Weight::ZERO, |total, item| {
            let count = u128::try_from(item.count).ok()?;
            total.checked_add(weight_of(item)?.checked_mul(count)?)
        })
}

#[cfg(test)]
mod tests {
    use azalea_registry::builtin::ItemKind;

    use super::*;
    use crate::components::MaxStackSize;

    fn bundle_of(items: &[ItemStack]) -> BundleContents {
        BundleContents {
            items: items.to_vec(),
        }
    }

    #[test]
    fn a_bundle_holds_one_stack_worth_of_items() {
        let empty = bundle_of(&[]);
        assert_eq!(
            empty.max_amount_to_add(&ItemStackData::new(ItemKind::Stone, 1)),
            64
        );
        assert_eq!(
            empty.max_amount_to_add(&ItemStackData::new(ItemKind::EnderPearl, 1)),
            16
        );
        assert_eq!(
            empty.max_amount_to_add(&ItemStackData::new(ItemKind::IronSword, 1)),
            1
        );

        // 32 stone are half of it, so 8 of the 16 ender pearls still fit
        let half = bundle_of(&[ItemStack::new(ItemKind::Stone, 32)]);
        assert_eq!(
            half.max_amount_to_add(&ItemStackData::new(ItemKind::EnderPearl, 1)),
            8
        );
        assert_eq!(
            half.max_amount_to_add(&ItemStackData::new(ItemKind::IronSword, 1)),
            0
        );

        let full = bundle_of(&[ItemStack::new(ItemKind::Stone, 64)]);
        assert_eq!(
            full.max_amount_to_add(&ItemStackData::new(ItemKind::Stone, 1)),
            0
        );
    }

    // BUNDLE_IN_BUNDLE_WEIGHT: a bundle weighs 1/16 plus its contents
    #[test]
    fn a_bundle_in_a_bundle_weighs_a_sixteenth_plus_its_contents() {
        let empty = bundle_of(&[]);
        assert_eq!(
            empty.max_amount_to_add(&ItemStackData::new(ItemKind::Bundle, 1)),
            16
        );

        let mut inner = ItemStackData::new(ItemKind::Bundle, 1);
        inner.set_component(bundle_of(&[ItemStack::new(ItemKind::Stone, 32)]));
        // 1/16 + 1/2 fits once in 1
        assert_eq!(empty.max_amount_to_add(&inner), 1);
        let holding_it = bundle_of(&[ItemStack::Present(inner)]);
        // 7/16 of the room is left: 28 stone
        assert_eq!(
            holding_it.max_amount_to_add(&ItemStackData::new(ItemKind::Stone, 1)),
            28
        );
    }

    // a stack size that doesn't divide 64 is still exact
    #[test]
    fn odd_stack_sizes_are_weighed_exactly() {
        let mut odd = ItemStackData::new(ItemKind::Stone, 1);
        odd.set_component(MaxStackSize { count: 99 });
        assert_eq!(bundle_of(&[]).max_amount_to_add(&odd), 99);

        let half = bundle_of(&[ItemStack::new(ItemKind::Dirt, 32)]);
        assert_eq!(half.max_amount_to_add(&odd), 49);

        // a stack size from the server that isn't a size at all fits nowhere
        let mut broken = ItemStackData::new(ItemKind::Stone, 1);
        broken.set_component(MaxStackSize { count: 0 });
        assert_eq!(bundle_of(&[]).max_amount_to_add(&broken), 0);
    }

    #[test]
    fn inserting_merges_into_the_same_item_and_moves_it_to_the_front() {
        let mut bundle = bundle_of(&[
            ItemStack::new(ItemKind::Dirt, 8),
            ItemStack::new(ItemKind::Stone, 8),
        ]);
        let mut stack = ItemStack::new(ItemKind::Stone, 60);
        // 16 of 64 are used, so 48 go in and 12 stay
        assert_eq!(bundle.try_insert(&mut stack), 48);
        assert_eq!(stack, ItemStack::new(ItemKind::Stone, 12));
        assert_eq!(
            bundle.items,
            vec![
                ItemStack::new(ItemKind::Stone, 56),
                ItemStack::new(ItemKind::Dirt, 8)
            ]
        );
        assert_eq!(bundle.try_insert(&mut stack), 0);

        let mut all = ItemStack::new(ItemKind::Stone, 3);
        let mut bundle = bundle_of(&[]);
        assert_eq!(bundle.try_insert(&mut all), 3);
        assert_eq!(all, ItemStack::Empty);
    }

    // Item.canFitInsideContainerItems
    #[test]
    fn shulker_boxes_do_not_go_in_bundles() {
        let mut bundle = bundle_of(&[]);
        let mut shulker = ItemStack::new(ItemKind::BlueShulkerBox, 1);
        assert_eq!(bundle.try_insert(&mut shulker), 0);
        assert_eq!(shulker, ItemStack::new(ItemKind::BlueShulkerBox, 1));
        assert!(bundle.items.is_empty());
    }

    #[test]
    fn removing_takes_the_selected_stack_or_the_first() {
        let items = [
            ItemStack::new(ItemKind::Dirt, 8),
            ItemStack::new(ItemKind::Stone, 8),
        ];
        let mut bundle = bundle_of(&items);
        assert_eq!(
            bundle.remove_one(Some(1)),
            Some(ItemStack::new(ItemKind::Stone, 8))
        );
        // an index that isn't in the bundle is no selection
        assert_eq!(
            bundle.remove_one(Some(5)),
            Some(ItemStack::new(ItemKind::Dirt, 8))
        );
        assert_eq!(bundle.remove_one(None), None);
    }

    #[test]
    fn only_bundle_items_have_bundle_contents() {
        assert_eq!(
            bundle_contents(&ItemStackData::new(ItemKind::RedBundle, 1)),
            Some(bundle_of(&[]))
        );
        assert_eq!(
            bundle_contents(&ItemStackData::new(ItemKind::Stone, 1)),
            None
        );
    }
}
