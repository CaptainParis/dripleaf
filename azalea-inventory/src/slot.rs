use std::{
    any::Any,
    borrow::Cow,
    fmt::{self, Debug},
    io::{self, Cursor, Write},
    sync::Arc,
};

use azalea_buf::{AzBuf, AzBufVar, BufReadError};
use azalea_core::{
    codec_utils::is_default, data_registry::ResolvableDataRegistry, registry_holder::RegistryHolder,
};
use azalea_registry::builtin::{DataComponentKind, EnchantmentEffectComponentKind, ItemKind};
use indexmap::IndexMap;
use serde::{Serialize, ser::SerializeMap};

use crate::{
    components::{self, DataComponentUnion},
    default_components::get_default_component,
};

/// Either an item in an inventory or nothing.
///
/// A `Present` stack that [is empty](ItemStackData::is_empty) (a count of zero
/// or less, or air) is the same as [`ItemStack::Empty`]: the two compare equal
/// and are written to the network identically.
#[derive(Clone, Debug, Default)]
pub enum ItemStack {
    #[default]
    Empty,
    Present(ItemStackData),
}

impl PartialEq for ItemStack {
    fn eq(&self, other: &Self) -> bool {
        // as_present_non_empty folds an empty `Present` into `Empty`, like
        // vanilla where every empty stack is interchangeable
        self.as_present_non_empty() == other.as_present_non_empty()
    }
}

impl ItemStack {
    /// Create a new [`ItemStack`] with the given number of [`ItemKind`]s.
    ///
    /// If item is air or the count isn't positive, then it'll be set to an
    /// empty `ItemStack`.
    pub fn new(item: ItemKind, count: i32) -> Self {
        let mut i = ItemStack::Present(ItemStackData::new(item, count));
        // set it to Empty if the item is air or if the count isn't positive
        i.update_empty();
        i
    }

    /// Check if the slot is ItemStack::Empty, if the count is <= 0, or if the
    /// item is air.
    ///
    /// This is the opposite of [`ItemStack::is_present`].
    pub fn is_empty(&self) -> bool {
        match self {
            ItemStack::Empty => true,
            ItemStack::Present(item) => item.is_empty(),
        }
    }
    /// Check if the slot is not ItemStack::Empty, if the count is > 0, and if
    /// the item is not air.
    ///
    /// This is the opposite of [`ItemStack::is_empty`].
    pub fn is_present(&self) -> bool {
        !self.is_empty()
    }

    /// Return the amount of the item in the slot, or 0 if the slot is empty.
    ///
    /// Note that it's possible for the count to be zero or negative when the
    /// slot is present.
    pub fn count(&self) -> i32 {
        match self {
            ItemStack::Empty => 0,
            ItemStack::Present(i) => i.count,
        }
    }

    /// Remove `count` items from this slot, returning the removed items.
    pub fn split(&mut self, count: u32) -> ItemStack {
        let returning_count = i32::min(i32::try_from(count).unwrap_or(i32::MAX), self.count());
        if returning_count == self.count() {
            return core::mem::replace(self, ItemStack::Empty);
        }
        match self {
            ItemStack::Empty => ItemStack::Empty,
            ItemStack::Present(i) => {
                let returning = i.split(count);
                if i.is_empty() {
                    *self = ItemStack::Empty;
                }
                ItemStack::Present(returning)
            }
        }
    }

    /// Get the `kind` of the item in this slot, or [`ItemKind::Air`]
    pub fn kind(&self) -> ItemKind {
        match self {
            ItemStack::Empty => ItemKind::Air,
            ItemStack::Present(i) => i.kind,
        }
    }

    /// Update whether this slot is empty, based on the count.
    pub fn update_empty(&mut self) {
        if let ItemStack::Present(i) = self
            && i.is_empty()
        {
            *self = ItemStack::Empty;
        }
    }

    /// Convert this slot into an [`ItemStackData`], if it's present.
    pub fn as_present(&self) -> Option<&ItemStackData> {
        match self {
            ItemStack::Empty => None,
            ItemStack::Present(i) => Some(i),
        }
    }

    pub fn as_present_mut(&mut self) -> Option<&mut ItemStackData> {
        match self {
            ItemStack::Empty => None,
            ItemStack::Present(i) => Some(i),
        }
    }

    /// Like [`Self::as_present`], but also `None` for a `Present` stack that
    /// [is empty](ItemStackData::is_empty).
    fn as_present_non_empty(&self) -> Option<&ItemStackData> {
        self.as_present().filter(|i| !i.is_empty())
    }

    pub fn component_patch(&self) -> &DataComponentPatch {
        self.as_present()
            .map_or(&EMPTY_DATA_COMPONENT_PATCH, |i| &i.component_patch)
    }

    /// Get the value of a data component for this item.
    ///
    /// This is used for things like getting the damage of an item, or seeing
    /// how much food it replenishes.
    pub fn get_component<'a, T: components::DataComponentTrait>(&'a self) -> Option<Cow<'a, T>> {
        self.as_present().and_then(|i| i.get_component::<T>())
    }

    pub fn with_component<
        T: components::EncodableDataComponent + components::DataComponentTrait,
    >(
        mut self,
        component: impl Into<Option<T>>,
    ) -> Self {
        if let ItemStack::Present(i) = &mut self {
            let component: Option<T> = component.into();
            let component: Option<DataComponentUnion> = component.map(|c| c.into());
            // SAFETY: the union was made from a T, whose kind is T::KIND. This
            // drops the value it replaces, which a plain map insert would
            // leak (the union is ManuallyDrop)
            unsafe {
                i.component_patch
                    .unchecked_insert_component(T::KIND, component)
            };
        }
        self
    }
}
impl Serialize for ItemStack {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            ItemStack::Empty => serializer.serialize_unit(),
            ItemStack::Present(i) => i.serialize(serializer),
        }
    }
}

/// An item in an inventory, with a count and a set of data components.
///
/// Usually you want [`ItemStack`] or
/// [`ItemKind`](azalea_registry::builtin::ItemKind) instead.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ItemStackData {
    #[serde(rename = "id")]
    pub kind: ItemKind,
    /// The amount of the item in this slot.
    ///
    /// The count can be zero or negative, but this is rare.
    pub count: i32,
    /// The item's components that the server set to be different from the
    /// defaults.
    #[serde(rename = "components", skip_serializing_if = "is_default")]
    pub component_patch: DataComponentPatch,
}

impl ItemStackData {
    /// Create a new [`ItemStackData`] with the given number of [`ItemKind`]s.
    pub fn new(item: ItemKind, count: i32) -> Self {
        ItemStackData {
            count,
            kind: item,
            component_patch: Default::default(),
        }
    }

    /// Remove `count` items from this slot, returning the removed items.
    pub fn split(&mut self, count: u32) -> ItemStackData {
        // counts come from the server (any i32), so no overflow. A stack with
        // a negative count has nothing to give, and taking "a negative amount"
        // from it would add items to it.
        let returning_count = i32::min(i32::try_from(count).unwrap_or(i32::MAX), self.count).max(0);
        let mut returning = self.clone();
        returning.count = returning_count;
        self.count = self.count.saturating_sub(returning_count);
        returning
    }

    /// Check if the count of the item is <= 0 or if the item is air.
    pub fn is_empty(&self) -> bool {
        self.count <= 0 || self.kind == ItemKind::Air
    }

    /// Whether this item is the same as another item, ignoring the count.
    ///
    /// ```
    /// # use azalea_inventory::ItemStackData;
    /// # use azalea_registry::builtin::ItemKind;
    /// let mut a = ItemStackData::from(ItemKind::Stone);
    /// let mut b = ItemStackData::new(ItemKind::Stone, 2);
    /// assert!(a.is_same_item_and_components(&b));
    ///
    /// b.kind = ItemKind::Dirt;
    /// assert!(!a.is_same_item_and_components(&b));
    /// ```
    pub fn is_same_item_and_components(&self, other: &ItemStackData) -> bool {
        self.kind == other.kind && self.component_patch == other.component_patch
    }

    /// Get the value of a data component for this item.
    ///
    /// This is used for things like getting the damage of an item, or seeing
    /// how much food it replenishes.
    ///
    /// A component that the patch explicitly removes is `None`, even if the
    /// item kind has it by default.
    pub fn get_component<'a, T: components::DataComponentTrait>(&'a self) -> Option<Cow<'a, T>> {
        match self.component_patch.get_entry::<T>() {
            Some(Some(c)) => Some(Cow::Borrowed(c)),
            // removed by the patch, so the default doesn't apply
            Some(None) => None,
            None => get_default_component::<T>(self.kind).map(|c| Cow::Owned(c)),
        }
    }

    /// Set the value of a data component for this item, like 1.21.4
    /// `ItemStack.set`.
    ///
    /// A value that's the default of the item's kind is taken out of the
    /// patch instead of being written to it (vanilla's
    /// `PatchedDataComponentMap.set`), so that the stack still compares equal
    /// to one that the server sends.
    pub fn set_component<T>(&mut self, value: T)
    where
        T: components::EncodableDataComponent + components::DataComponentTrait + PartialEq,
    {
        if get_default_component::<T>(self.kind).as_ref() == Some(&value) {
            self.component_patch.remove_entry(T::KIND);
        } else {
            // SAFETY: the union is made from a T, whose kind is T::KIND
            unsafe {
                self.component_patch
                    .unchecked_insert_component(T::KIND, Some(value.into()))
            };
        }
    }

    /// Whether one of this item's enchantments has the `prevent_armor_change`
    /// effect, which is what Curse of Binding is in vanilla's data (1.21.4
    /// `EnchantmentHelper.has(stack, PREVENT_ARMOR_CHANGE)`).
    ///
    /// Enchantments are defined by the server, so this needs its registries.
    /// An enchantment that isn't in them doesn't count.
    pub fn prevents_armor_change(&self, registries: &RegistryHolder) -> bool {
        self.get_component::<components::Enchantments>()
            .is_some_and(|enchantments| {
                enchantments.levels.keys().any(|enchantment| {
                    enchantment.resolve(registries).is_some_and(|(_, data)| {
                        data.has_kind(EnchantmentEffectComponentKind::PreventArmorChange)
                    })
                })
            })
    }
}

impl AzBuf for ItemStack {
    const MIN_ENCODED_SIZE: usize = 1;

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        // item stacks contain item stacks (container, bundle contents,
        // charged projectiles, use remainder), so their depth is bounded
        let _nesting = azalea_buf::limits::enter_nesting()?;
        let count = i32::azalea_read_var(buf)?;
        if count <= 0 {
            Ok(ItemStack::Empty)
        } else {
            let kind = ItemKind::azalea_read(buf)?;
            let component_patch = DataComponentPatch::azalea_read(buf)?;
            Ok(ItemStack::from(ItemStackData {
                count,
                kind,
                component_patch,
            }))
        }
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        // 1.21.4 ItemStack.OPTIONAL_STREAM_CODEC writes only a zero count for
        // every empty stack. The reader stops after a count <= 0, so writing
        // the kind and components of an empty `Present` would corrupt the
        // rest of the packet.
        match self.as_present_non_empty() {
            None => 0_i32.azalea_write_var(buf)?,
            Some(i) => {
                i.count.azalea_write_var(buf)?;
                i.kind.azalea_write(buf)?;
                i.component_patch.azalea_write(buf)?;
            }
        };
        Ok(())
    }
}

impl From<ItemStackData> for ItemStack {
    fn from(item: ItemStackData) -> Self {
        if item.is_empty() {
            ItemStack::Empty
        } else {
            ItemStack::Present(item)
        }
    }
}
impl From<ItemKind> for ItemStack {
    fn from(item: ItemKind) -> Self {
        ItemStack::new(item, 1)
    }
}
impl From<(ItemKind, i32)> for ItemStack {
    fn from(item: (ItemKind, i32)) -> Self {
        ItemStack::new(item.0, item.1)
    }
}
impl From<ItemKind> for ItemStackData {
    fn from(item: ItemKind) -> Self {
        ItemStackData::new(item, 1)
    }
}
impl From<(ItemKind, i32)> for ItemStackData {
    fn from(item: (ItemKind, i32)) -> Self {
        ItemStackData::new(item.0, item.1)
    }
}

/// An update to an item's data components.
///
/// Note that in vanilla items come with their own set of default components,
/// and Azalea does not implement that yet.
///
/// Cloning a patch is cheap: the clones share their entries until one of
/// them is changed, which then gets its own copy.
#[derive(Clone, Default)]
pub struct DataComponentPatch {
    /// `None` for a patch without entries, which is most items: it has no
    /// allocation. The entries are shared between clones and copied on write
    /// ([`Arc::make_mut`]).
    components: Option<Arc<PatchEntries>>,
}

static EMPTY_DATA_COMPONENT_PATCH: DataComponentPatch = DataComponentPatch { components: None };

/// The entries of a [`DataComponentPatch`], in the order that they were first
/// set: the value that the patch sets for a component, or `None` for a
/// component that it removes.
///
/// Invariant: every value is of the kind that it's the entry of. The values
/// are `ManuallyDrop` (they're in a union), so this drops and clones them as
/// their kind.
#[derive(Default)]
struct PatchEntries(IndexMap<DataComponentKind, Option<DataComponentUnion>>);

impl PatchEntries {
    /// Set the entry of `kind`, dropping the value that it replaces.
    ///
    /// # Safety
    /// A `Some` value must be of `kind`.
    unsafe fn insert(&mut self, kind: DataComponentKind, value: Option<DataComponentUnion>) {
        if let Some(Some(mut replaced)) = self.0.insert(kind, value) {
            // SAFETY: it was the entry of `kind`, so it's of that kind
            // (invariant). It's out of the map, so nothing drops it again.
            unsafe { replaced.drop_as(kind) };
        }
    }

    /// Take the entry of `kind` out, dropping its value.
    fn remove_entry(&mut self, kind: DataComponentKind) {
        if let Some(Some(mut removed)) = self.0.shift_remove(&kind) {
            // SAFETY: it was the entry of `kind`, so it's of that kind
            // (invariant). It's out of the map, so nothing drops it again.
            unsafe { removed.drop_as(kind) };
        }
    }
}

impl Clone for PatchEntries {
    fn clone(&self) -> Self {
        // the values go into a PatchEntries as they're cloned, so that they
        // are dropped if a later clone panics
        let mut cloned = PatchEntries(IndexMap::with_capacity(self.0.len()));
        for (&kind, component) in &self.0 {
            // SAFETY: the value is of its entry's kind (invariant)
            let component = component.as_ref().map(|c| unsafe { c.clone_as(kind) });
            cloned.0.insert(kind, component);
        }
        cloned
    }
}

impl Drop for PatchEntries {
    fn drop(&mut self) {
        // the component values are ManuallyDrop since they're in a union
        for (kind, component) in &mut self.0 {
            if let Some(component) = component {
                // SAFETY: the value is of its entry's kind (invariant), and
                // the map is dropped after this without dropping its values
                unsafe { component.drop_as(*kind) };
            }
        }
    }
}

impl From<PatchEntries> for DataComponentPatch {
    fn from(entries: PatchEntries) -> Self {
        DataComponentPatch {
            components: (!entries.0.is_empty()).then(|| Arc::new(entries)),
        }
    }
}

impl DataComponentPatch {
    /// Returns the value of the component in the generic argument for this
    /// item.
    ///
    /// ```
    /// # use azalea_inventory::{ItemStackData, DataComponentPatch, components};
    /// # use azalea_registry::builtin::ItemKind;
    /// # fn example(item: &ItemStackData) -> Option<()> {
    /// let item_nutrition = item.component_patch.get::<components::Food>()?.nutrition;
    /// # Some(())
    /// # }
    /// ```
    pub fn get<T: components::DataComponentTrait>(&self) -> Option<&T> {
        self.get_entry::<T>().flatten()
    }

    /// Returns what this patch says about the component in the generic
    /// argument.
    ///
    /// - `None`: the patch doesn't mention it, so the item's default applies.
    /// - `Some(None)`: the patch removes it, so the item doesn't have it even
    ///   if its kind has one by default.
    /// - `Some(Some(_))`: the patch sets it.
    ///
    /// ```
    /// # use azalea_inventory::{ItemStack, components};
    /// # use azalea_registry::builtin::ItemKind;
    /// let item = ItemStack::from(ItemKind::Apple).with_component::<components::Food>(None);
    /// let patch = item.component_patch();
    /// assert!(matches!(patch.get_entry::<components::Food>(), Some(None)));
    /// assert!(patch.get_entry::<components::Damage>().is_none());
    /// ```
    pub fn get_entry<T: components::DataComponentTrait>(&self) -> Option<Option<&T>> {
        self.get_kind_entry(T::KIND)
            .map(|component| component.and_then(|c| (c as &dyn Any).downcast_ref::<T>()))
    }

    pub fn get_kind(
        &self,
        kind: DataComponentKind,
    ) -> Option<&dyn components::EncodableDataComponent> {
        self.get_kind_entry(kind).flatten()
    }

    /// Like [`Self::get_entry`], but for a component kind known only at
    /// runtime.
    pub fn get_kind_entry(
        &self,
        kind: DataComponentKind,
    ) -> Option<Option<&dyn components::EncodableDataComponent>> {
        self.entries()?.get(&kind).map(|c| {
            c.as_ref().map(|c| {
                // SAFETY: we just got the component from the map, so it must be
                // the correct kind
                unsafe { c.as_kind(kind) }
            })
        })
    }

    /// Returns whether this patch removes the component in the generic
    /// argument (so the item doesn't have it, whatever its kind's default
    /// is).
    pub fn is_removed<T: components::DataComponentTrait>(&self) -> bool {
        self.is_removed_kind(T::KIND)
    }

    /// Like [`Self::is_removed`], but for a component kind known only at
    /// runtime.
    pub fn is_removed_kind(&self, kind: DataComponentKind) -> bool {
        matches!(self.get_kind_entry(kind), Some(None))
    }

    /// Returns whether the component in the generic argument is present for
    /// this item.
    ///
    /// ```
    /// # use azalea_inventory::{ItemStackData, DataComponentPatch, components};
    /// # use azalea_registry::builtin::ItemKind;
    /// # let item = ItemStackData::from(ItemKind::Stone);
    /// let is_edible = item.component_patch.has::<components::Food>();
    /// # assert!(!is_edible);
    /// ```
    pub fn has<T: components::DataComponentTrait>(&self) -> bool {
        self.has_kind(T::KIND)
    }

    pub fn has_kind(&self, kind: DataComponentKind) -> bool {
        self.get_kind(kind).is_some()
    }

    pub fn iter<'a>(
        &'a self,
    ) -> impl Iterator<
        Item = (
            DataComponentKind,
            Option<&'a dyn components::EncodableDataComponent>,
        ),
    > + 'a {
        self.entries()
            .into_iter()
            .flatten()
            .map(|(&kind, component)| {
                // SAFETY: the value is of its entry's kind
                let component = component.as_ref().map(|c| unsafe { c.as_kind(kind) });
                (kind, component)
            })
    }

    /// The entries of this patch, or `None` if it never had any.
    fn entries(&self) -> Option<&IndexMap<DataComponentKind, Option<DataComponentUnion>>> {
        self.components.as_deref().map(|entries| &entries.0)
    }

    /// Take what this patch says about a component out of it, so that the
    /// default of the item's kind applies again.
    fn remove_entry(&mut self, kind: DataComponentKind) {
        let Some(components) = &mut self.components else {
            return;
        };
        // checked first, so that entries that are shared with a clone aren't
        // copied to take nothing out of them
        if !components.0.contains_key(&kind) {
            return;
        }
        if components.0.len() == 1 {
            // it was the only entry: back to the patch without an allocation
            self.components = None;
        } else {
            Arc::make_mut(components).remove_entry(kind);
        }
    }

    /// Insert a new component into this patch, or mark a component as removed.
    ///
    /// # Safety
    /// The [`DataComponentUnion`] must be of the correct kind.
    pub unsafe fn unchecked_insert_component(
        &mut self,
        kind: DataComponentKind,
        value: Option<DataComponentUnion>,
    ) {
        // entries that are shared with a clone are copied here, and the copy
        // is what's changed
        let entries = Arc::make_mut(self.components.get_or_insert_default());
        // SAFETY: the caller says that the value is of `kind`
        unsafe { entries.insert(kind, value) };
    }
}

impl AzBuf for DataComponentPatch {
    const MIN_ENCODED_SIZE: usize = 2; // two VarInt counts

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        let components_with_data_count = u32::azalea_read_var(buf)?;
        let components_without_data_count = u32::azalea_read_var(buf)?;

        if components_without_data_count == 0 && components_with_data_count == 0 {
            return Ok(DataComponentPatch::default());
        }

        // if a later component can't be read, dropping this drops the ones
        // that were
        let mut entries = PatchEntries::default();

        for _ in 0..components_with_data_count {
            let component_kind = DataComponentKind::azalea_read(buf)?;
            let component_data = DataComponentUnion::azalea_read_as(component_kind, buf)?;
            // SAFETY: it must be of the correct type because we just read using
            // azalea_read_as
            unsafe { entries.insert(component_kind, Some(component_data)) };
        }

        for _ in 0..components_without_data_count {
            let component_kind = DataComponentKind::azalea_read(buf)?;
            // SAFETY: the value is None so the kind doesn't matter anyways
            unsafe { entries.insert(component_kind, None) };
        }

        Ok(entries.into())
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        let mut components_with_data_count: u32 = 0;
        let mut components_without_data_count: u32 = 0;
        if let Some(components) = self.entries() {
            for component in components.values() {
                if component.is_some() {
                    components_with_data_count += 1;
                } else {
                    components_without_data_count += 1;
                }
            }
        }

        components_with_data_count.azalea_write_var(buf)?;
        components_without_data_count.azalea_write_var(buf)?;

        let Some(components) = self.entries() else {
            return Ok(());
        };
        for (kind, component) in components.iter() {
            if let Some(component) = component {
                kind.azalea_write(buf)?;
                // 1.21.4 DataComponentPatch.STREAM_CODEC: the value follows
                // its type with no length in between, so it's written
                // straight into the buffer.
                // SAFETY: we got the component from the map and are passing in
                // the same kind
                unsafe { component.azalea_write_as(*kind, buf) }?;
            }
        }

        for (kind, component) in components.iter() {
            if component.is_none() {
                kind.azalea_write(buf)?;
            }
        }

        Ok(())
    }
}

impl Debug for DataComponentPatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(components) = self.entries() {
            f.debug_set().entries(components.keys()).finish()
        } else {
            f.debug_set().finish()
        }
    }
}
impl PartialEq for DataComponentPatch {
    fn eq(&self, other: &Self) -> bool {
        let (Some(components), Some(other_components)) = (self.entries(), other.entries()) else {
            return self.entries().map_or(0, IndexMap::len)
                == other.entries().map_or(0, IndexMap::len);
        };
        if components.len() != other_components.len() {
            return false;
        }
        for (kind, component) in components.iter() {
            let Some(other_component) = other_components.get(kind) else {
                return false;
            };
            // we can't use PartialEq, but we can use our own eq method
            if let Some(component) = component {
                let Some(other_component) = other_component else {
                    return false;
                };
                // SAFETY: we already checked that the kinds are the same, and
                // we got the components from the map, so they
                // must be the correct kinds
                if !unsafe { component.eq_as(other_component, *kind) } {
                    return false;
                }
            } else if other_component.is_some() {
                return false;
            }
        }
        true
    }
}

impl Serialize for DataComponentPatch {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let components = self.entries();
        let mut s = serializer.serialize_map(Some(components.map_or(0, IndexMap::len)))?;
        for (kind, component) in components.into_iter().flatten() {
            if let Some(component) = component {
                // SAFETY: the value is of its entry's kind
                unsafe { component.serialize_entry_as(&mut s, *kind) }?;
            } else {
                #[derive(Serialize)]
                struct EmptyComponent;
                s.serialize_entry(&format!("!{kind}"), &EmptyComponent)?;
            }
        }
        s.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Food, MapId};

    // a stack whose count the server made negative has nothing to split off
    #[test]
    fn splitting_a_negative_stack_takes_nothing() {
        let mut negative = ItemStackData::new(ItemKind::Stone, -3);
        let taken = negative.split(5);
        assert_eq!(taken.count, 0);
        assert_eq!(negative.count, -3);

        let mut some = ItemStackData::new(ItemKind::Stone, 10);
        assert_eq!(some.split(4).count, 4);
        assert_eq!(some.count, 6);
        assert_eq!(some.split(u32::MAX).count, 6);
        assert_eq!(some.count, 0);
        assert_eq!(some.split(1).count, 0);
    }

    // PatchedDataComponentMap.set: the default of the item's kind isn't
    // written to the patch
    #[test]
    fn setting_a_component_to_its_default_leaves_no_patch() {
        use crate::components::BundleContents;

        let mut bundle = ItemStackData::new(ItemKind::Bundle, 1);
        let fresh = bundle.clone();
        bundle.set_component(BundleContents {
            items: vec![ItemStack::new(ItemKind::Stone, 1)],
        });
        assert!(!bundle.is_same_item_and_components(&fresh));
        assert_eq!(
            bundle
                .get_component::<BundleContents>()
                .unwrap()
                .items
                .len(),
            1
        );

        bundle.set_component(BundleContents { items: vec![] });
        assert!(bundle.is_same_item_and_components(&fresh));
        assert!(
            bundle
                .component_patch
                .get_entry::<BundleContents>()
                .is_none()
        );

        // an item without that default keeps what it's given
        let mut stone = ItemStackData::new(ItemKind::Stone, 1);
        stone.set_component(MapId { id: 3 });
        assert_eq!(stone.get_component::<MapId>().unwrap().id, 3);
    }

    #[test]
    fn test_get_component() {
        let item = ItemStack::from(ItemKind::Map).with_component(MapId { id: 1 });
        let map_id = item.get_component::<MapId>().unwrap();
        assert_eq!(map_id.id, 1);
    }

    /// A component the patch removes must not come back through the item
    /// kind's default (an apple whose `food` was removed isn't edible).
    #[test]
    fn removed_component_does_not_fall_back_to_the_default() {
        let apple = ItemStack::from(ItemKind::Apple);
        assert!(apple.get_component::<Food>().is_some());
        assert!(apple.component_patch().get_entry::<Food>().is_none());
        assert!(!apple.component_patch().is_removed::<Food>());

        let inedible = apple.with_component::<Food>(None);
        assert!(inedible.get_component::<Food>().is_none());
        assert!(matches!(
            inedible.component_patch().get_entry::<Food>(),
            Some(None)
        ));
        assert!(inedible.component_patch().is_removed::<Food>());
        assert!(inedible.component_patch().get::<Food>().is_none());

        let patched = ItemStack::from(ItemKind::Stone).with_component(MapId { id: 7 });
        assert_eq!(
            patched
                .component_patch()
                .get_entry::<MapId>()
                .flatten()
                .map(|m| m.id),
            Some(7)
        );
    }

    fn written(stack: &ItemStack) -> Vec<u8> {
        let mut buf = Vec::new();
        stack.azalea_write(&mut buf).unwrap();
        buf
    }

    /// An empty `Present` (count 0, negative, or air) is written as the
    /// single zero count the reader expects. It used to be followed by the
    /// kind and components, which the server then read as the next fields of
    /// the packet.
    #[test]
    fn empty_present_stack_is_written_as_a_single_zero() {
        let empties = [
            ItemStack::Empty,
            ItemStack::Present(ItemStackData::new(ItemKind::Stone, 0)),
            ItemStack::Present(ItemStackData::new(ItemKind::Stone, -3)),
            ItemStack::Present(ItemStackData::new(ItemKind::Air, 5)),
        ];
        for stack in &empties {
            assert_eq!(written(stack), [0], "{stack:?}");
        }

        // a packet with an empty stack followed by another field round-trips
        let mut buf = written(&empties[1]);
        42_u8.azalea_write(&mut buf).unwrap();
        let mut cursor = Cursor::new(buf.as_slice());
        assert_eq!(
            ItemStack::azalea_read(&mut cursor).unwrap(),
            ItemStack::Empty
        );
        assert_eq!(u8::azalea_read(&mut cursor).unwrap(), 42);

        let stone = ItemStack::new(ItemKind::Stone, 3);
        let bytes = written(&stone);
        assert_eq!(
            ItemStack::azalea_read(&mut Cursor::new(bytes.as_slice())).unwrap(),
            stone
        );
    }

    #[test]
    fn empty_present_stack_equals_empty() {
        let zero = ItemStack::Present(ItemStackData::new(ItemKind::Stone, 0));
        let air = ItemStack::Present(ItemStackData::new(ItemKind::Air, 1));
        assert_eq!(zero, ItemStack::Empty);
        assert_eq!(ItemStack::Empty, zero);
        assert_eq!(zero, air);
        assert_ne!(ItemStack::new(ItemKind::Stone, 1), ItemStack::Empty);
        assert_ne!(
            ItemStack::new(ItemKind::Stone, 1),
            ItemStack::new(ItemKind::Stone, 2)
        );
        assert_eq!(
            ItemStack::new(ItemKind::Stone, 2),
            ItemStack::new(ItemKind::Stone, 2)
        );
    }
}
