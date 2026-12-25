//! A Taffy tree that resolves calc() exactly.
//!
//! `TaffyTree` resolves every calc() to 0. This tree keeps each calc() as a (percent, px) pair and resolves it
//! when taffy asks, against the basis taffy gives that property. The traits and the dispatch mirror the view
//! `TaffyTree` uses internally, with calc resolution added.
//!
//! A tree is laid out once, or kept (`retained`) and laid out again after part of it changed. Every cached layout is a
//! function of the box, of what is under it and of the size asked for, so a box whose subtree did not change answers from
//! its cache. `start_first` drops the ones that this does not hold for.

use std::collections::HashMap;

use taffy::prelude::*;
use taffy::{
    compute_block_layout, compute_cached_layout, compute_flexbox_layout, compute_grid_layout, compute_hidden_layout,
    compute_oof_layout, compute_root_layout, Cache, CacheTree, LayoutBlockContainer,
    LayoutContainingBlock, LayoutFlexboxContainer, LayoutGridContainer, LayoutInput, LayoutOutput, LayoutPartialTree,
    CalcHandle, RunMode, TaffyResult, TraversePartialTree, TraverseTree,
};

/// Each calc() as (percent as a fraction, px offset), indexed by its handle.
pub(crate) type CalcTable = Vec<(f32, f32)>;

/// Resolves a calc() handle against the basis taffy gives its property.
pub(crate) fn calc_value(calcs: &[(f32, f32)], handle: CalcHandle, basis: f32) -> f32 {
    let (pct, px) = calcs[((handle.to_bits() >> 3) - 1) as usize];
    pct * basis + px
}

struct Node<C> {
    style: Style,
    cache: Cache,
    unrounded: Layout,
    final_layout: Layout,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    hoisted: Vec<NodeId>,
    context: Option<C>,
    /// The caches and boxes of the pass that has room for scroll bars, when a retained tree needed one.
    second: Option<Box<Pass>>,
    /// Whether the last layout gave out-of-flow boxes to an ancestor, by their ids in this tree.
    hands_up: bool,
}

/// What one layout pass leaves on a box.
#[derive(Clone)]
struct Pass {
    cache: Cache,
    unrounded: Layout,
}

/// The most calc() values that go on to the tree built after this one.
const MAX_KEPT_CALCS: usize = 4096;

/// A taffy tree whose calc() values are resolved during layout. `C` is the context a measure function receives.
pub(crate) struct CalcTree<C> {
    nodes: Vec<Node<C>>,
    calcs: CalcTable,
    /// The place in `calcs` of each value of a retained tree, so that one value has one handle.
    known_calcs: HashMap<(u32, u32), usize>,
    /// Whether the tree is laid out again after a change. The two passes of a layout then have a cache each.
    pub(crate) retained: bool,
    /// Whether the pass that runs is the second one of a retained tree.
    in_second: bool,
    /// The boxes the last layout reserved a scroll bar in, with the style each had before.
    reserved: Vec<(NodeId, Style)>,
    /// The boxes whose caches depend on more than their key, with every box around one.
    impure: Vec<bool>,
    /// The id of each element of a retained tree, by its address, while the tree is built.
    pub(crate) tags: Tags,
}

/// The id of each element of a tree, by the address of the element.
pub type Tags = HashMap<usize, u32>;

impl<C> CalcTree<C> {
    pub(crate) fn new() -> Self {
        Self {
            nodes: Vec::new(),
            calcs: Vec::new(),
            known_calcs: HashMap::new(),
            retained: false,
            in_second: false,
            reserved: Vec::new(),
            impure: Vec::new(),
            tags: Tags::new(),
        }
    }

    /// A tree that is laid out again as it changes. `before` is the one it takes the place of.
    pub(crate) fn retained(tags: Tags, before: Option<&Self>) -> Self {
        let mut tree = Self { retained: true, tags, ..Self::new() };
        if let Some(before) = before.filter(|before| before.calcs.len() <= MAX_KEPT_CALCS) {
            // One value has the same handle in both, so that the styles with it are equal.
            tree.calcs.clone_from(&before.calcs);
            tree.known_calcs.clone_from(&before.known_calcs);
        }
        tree
    }

    /// The id that `tags` has for the element `el`.
    pub(crate) fn tag<T>(&self, el: &T) -> Option<u32> {
        self.tags.get(&(std::ptr::from_ref(el) as usize)).copied()
    }

    /// A handle for `pct`% + `px` to put in a style. Taffy needs it non-zero with its low 3 bits clear.
    pub(crate) fn calc(&mut self, pct: f32, px: f32) -> CalcHandle {
        let next = self.calcs.len();
        let at = if self.retained { *self.known_calcs.entry((pct.to_bits(), px.to_bits())).or_insert(next) } else { next };
        if at == next {
            self.calcs.push((pct / 100.0, px));
        }
        CalcHandle::from_bits((at as u64 + 1) << 3)
    }

    fn push(&mut self, style: Style, context: Option<C>) -> NodeId {
        self.nodes.push(Node {
            style,
            cache: Cache::new(),
            unrounded: Layout::new(),
            final_layout: Layout::new(),
            parent: None,
            children: Vec::new(),
            hoisted: Vec::new(),
            context,
            second: None,
            hands_up: false,
        });
        NodeId::from(self.nodes.len() - 1)
    }

    pub(crate) fn new_leaf(&mut self, style: Style) -> TaffyResult<NodeId> {
        Ok(self.push(style, None))
    }

    pub(crate) fn new_leaf_with_context(&mut self, style: Style, context: C) -> TaffyResult<NodeId> {
        Ok(self.push(style, Some(context)))
    }

    pub(crate) fn new_with_children(&mut self, style: Style, children: &[NodeId]) -> TaffyResult<NodeId> {
        let id = self.push(style, None);
        for child in children {
            self.nodes[usize::from(*child)].parent = Some(id);
        }
        self.nodes[usize::from(id)].children = children.to_vec();
        Ok(id)
    }

    pub(crate) fn style(&self, id: NodeId) -> TaffyResult<&Style> {
        Ok(&self.nodes[usize::from(id)].style)
    }

    pub(crate) fn set_style(&mut self, id: NodeId, style: Style) -> TaffyResult<()> {
        self.nodes[usize::from(id)].style = style;
        Ok(())
    }

    /// Forgets the cached layout of `id` and of its ancestors, the boxes whose size a change to `id` moves. A box beside
    /// the path keeps its cache: its inputs did not change, so its layout is the same.
    pub(crate) fn clear_caches_above(&mut self, id: NodeId) {
        let mut at = Some(id);
        while let Some(node) = at {
            let node = &mut self.nodes[usize::from(node)];
            node.cache.clear();
            node.second = None;
            at = node.parent;
        }
    }

    pub(crate) fn context(&self, id: NodeId) -> Option<&C> {
        self.nodes[usize::from(id)].context.as_ref()
    }

    pub(crate) fn context_mut(&mut self, id: NodeId) -> Option<&mut C> {
        self.nodes[usize::from(id)].context.as_mut()
    }

    /// Gives the boxes with a scroll bar the style they had before it.
    pub(crate) fn unreserve(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.reserved)
            .into_iter()
            .map(|(id, style)| {
                self.nodes[usize::from(id)].style = style;
                id
            })
            .collect()
    }

    /// Notes that the box `id` gets room for a scroll bar in the next pass, with `style`.
    pub(crate) fn reserve(&mut self, id: NodeId, style: Style) {
        let before = std::mem::replace(&mut self.nodes[usize::from(id)].style, style);
        self.reserved.push((id, before));
    }

    /// Before a retained tree is laid out: drops the caches that depend on more than their key, as it would start without them
    /// if it were new. A box with a height in percent is measured against its parent's height, which the key of a measure
    /// leaves out. A block in a block is laid out around the floats beside it.
    fn drop_impure(&mut self) {
        let mut impure = std::mem::take(&mut self.impure);
        impure.clear();
        impure.resize(self.nodes.len(), false);
        for at in 0..self.nodes.len() {
            let node = &self.nodes[at];
            let heights = [node.style.size.height.into_raw(), node.style.min_size.height.into_raw(), node.style.max_size.height.into_raw()];
            let is_block = |node: &Node<C>| node.style.display == Display::Block;
            if heights.iter().any(|height| height.uses_percentage())
                || (is_block(node) && node.parent.is_some_and(|parent| is_block(&self.nodes[usize::from(parent)])))
            {
                let mut next = Some(NodeId::from(at));
                while let Some(id) = next.filter(|id| !std::mem::replace(&mut impure[usize::from(*id)], true)) {
                    let node = &mut self.nodes[usize::from(id)];
                    node.cache.clear();
                    node.second = None;
                    next = node.parent;
                }
            }
        }
        self.impure = impure;
    }

    /// Starts a layout of the whole tree, before its scroll bars are known.
    pub(crate) fn start_first(&mut self) {
        if self.retained {
            self.drop_impure();
        }
    }

    /// Starts the second pass of a layout, in which the boxes of `reserved` have their bar. `last` are those that had it in the
    /// last layout. The boxes from them up are laid out again and the rest keeps its cache. A retained tree keeps the caches
    /// of the two passes apart, so that the next layout finds both.
    pub(crate) fn start_second(&mut self, root: NodeId, last: &[NodeId]) {
        let now: Vec<NodeId> = self.reserved.iter().map(|(id, _)| *id).collect();
        if !self.retained {
            now.into_iter().for_each(|id| self.clear_caches_above(id));
            return;
        }
        // A box that got its bar or lost it, and what is around it, has nothing to keep from the last second pass.
        for &id in now.iter().filter(|id| !last.contains(id)).chain(last.iter().filter(|id| !now.contains(id))) {
            let mut at = Some(id);
            while let Some(node) = at {
                self.nodes[usize::from(node)].second = None;
                at = self.nodes[usize::from(node)].parent;
            }
        }
        let mut barred = vec![false; self.nodes.len()];
        for id in now {
            let mut at = Some(id);
            while let Some(node) = at.filter(|id| !std::mem::replace(&mut barred[usize::from(*id)], true)) {
                at = self.nodes[usize::from(node)].parent;
            }
        }
        let first_time = last.is_empty();
        let mut left = vec![(root, first_time)];
        while let Some((id, copy)) = left.pop() {
            let at = usize::from(id);
            let node = &mut self.nodes[at];
            // An impure box answers in the second pass with what the first one left, so all of its subtree is as that left it.
            let copy = !barred[at] && (copy || self.impure[at]);
            if copy {
                node.second = Some(Box::new(Pass { cache: node.cache.clone(), unrounded: node.unrounded }));
            } else if node.second.is_none() {
                node.second = Some(Box::new(Pass { cache: Cache::new(), unrounded: node.unrounded }));
            }
            left.extend(node.children.iter().map(|child| (*child, copy || first_time)));
        }
        self.in_second = true;
    }

    /// Drops what a second pass left, for a layout that needed none.
    pub(crate) fn forget_second(&mut self) {
        self.nodes.iter_mut().for_each(|node| node.second = None);
    }
    /// Takes the caches of `before`, the tree this one replaces, for each box whose subtree is the same in both, by `same` for
    /// the contexts, which moves what the last layout left in one. Neither tree has room for scroll bars. Returns the boxes of `reserved`, ids of `before`, in this tree.
    pub(crate) fn adopt(
        &mut self,
        root: NodeId,
        mut before: Self,
        before_root: NodeId,
        reserved: &[NodeId],
        same: fn(&mut C, &mut C) -> bool,
    ) -> Vec<NodeId> {
        let mut taken = vec![None; before.nodes.len()];
        self.adopt_box(root, &mut before, before_root, &mut taken, same);
        reserved.iter().filter_map(|id| taken[usize::from(*id)]).collect()
    }

    /// `adopt` for one box. Returns whether its subtree was the same, and so has the caches it had. `taken` says of each box
    /// of `before` which one it was compared with, if any.
    fn adopt_box(
        &mut self,
        id: NodeId,
        before: &mut Self,
        old: NodeId,
        taken: &mut [Option<NodeId>],
        same: fn(&mut C, &mut C) -> bool,
    ) -> bool {
        let (at, was) = (usize::from(id), usize::from(old));
        if taken[was].is_some() {
            return false;
        }
        taken[was] = Some(id);
        let (children, others) = (std::mem::take(&mut self.nodes[at].children), std::mem::take(&mut before.nodes[was].children));
        let shared = children.len().min(others.len());
        // A list that lost or got an item is the same up to it and from it on.
        let mut front = 0;
        while front < shared && self.adopt_box(children[front], before, others[front], taken, same) {
            front += 1;
        }
        let mut back = 0;
        while back < shared - front
            && self.adopt_box(children[children.len() - 1 - back], before, others[others.len() - 1 - back], taken, same)
        {
            back += 1;
        }
        for middle in front..shared - back {
            self.adopt_box(children[middle], before, others[middle], taken, same);
        }
        let whole = front == children.len() && front == others.len();
        self.nodes[at].children = children;
        let (node, old) = (&mut self.nodes[at], &mut before.nodes[was]);
        let same = whole
            && !old.hands_up
            && node.style == old.style
            && match (&mut node.context, &mut old.context) {
                (Some(context), Some(other)) => same(context, other),
                (None, None) => true,
                _ => false,
            };
        if same {
            node.cache = std::mem::take(&mut old.cache);
            (node.unrounded, node.second, node.hands_up) = (old.unrounded, old.second.take(), false);
        }
        same
    }

    pub(crate) fn layout(&self, id: NodeId) -> TaffyResult<&Layout> {
        Ok(&self.nodes[usize::from(id)].final_layout)
    }

    pub(crate) fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[usize::from(id)].parent
    }

    pub(crate) fn remove_child(&mut self, parent: NodeId, child: NodeId) -> TaffyResult<NodeId> {
        let children = &mut self.nodes[usize::from(parent)].children;
        if let Some(index) = children.iter().position(|c| *c == child) {
            children.remove(index);
        }
        self.nodes[usize::from(child)].parent = None;
        Ok(child)
    }

    /// Lays out `root` in `available` once and rounds every box. `measure` lays out a childless box. It gets the
    /// calc() table so it can resolve the calc() values in that box's style.
    pub(crate) fn compute_layout_with_measure<M>(
        &mut self,
        root: NodeId,
        available: Size<AvailableSpace>,
        measure: M,
    ) -> TaffyResult<()>
    where
        M: FnMut(LayoutInput, NodeId, Option<&mut C>, &Style, &[(f32, f32)]) -> LayoutOutput,
    {
        let mut view = View { tree: self, measure };
        compute_root_layout(&mut view, root, available);
        // Boxes keep their fractional layout, as a browser does. Taffy rounds each box to whole px, which moves a text
        // line by up to half a px and puts its glyphs a device px off the browser's.
        let in_second = std::mem::take(&mut view.tree.in_second);
        for node in view.tree.nodes.iter_mut() {
            node.final_layout = node.second.as_ref().filter(|_| in_second).map_or(node.unrounded, |second| second.unrounded);
        }
        Ok(())
    }

    /// Lays out `root` with plain leaves: a childless box has no text and measures to zero.
    #[cfg(test)]
    pub(crate) fn compute_layout(&mut self, root: NodeId, available: Size<AvailableSpace>) -> TaffyResult<()> {
        self.compute_layout_with_measure(root, available, |inputs, _, _, style, calcs| {
            taffy::compute_leaf_layout(inputs, style, |handle, basis| calc_value(calcs, handle, basis), |_, _| Size::ZERO)
        })
    }
}

/// The view taffy lays out. It holds the measure function for childless boxes.
struct View<'t, C, M> {
    tree: &'t mut CalcTree<C>,
    measure: M,
}

impl<C, M> View<'_, C, M>
where
    M: FnMut(LayoutInput, NodeId, Option<&mut C>, &Style, &[(f32, f32)]) -> LayoutOutput,
{
    fn compute_child(
        &mut self,
        node_id: NodeId,
        inputs: LayoutInput,
        block_ctx: Option<&mut taffy::BlockContext<'_>>,
    ) -> LayoutOutput {
        // A box inside a display:none subtree is laid out as hidden, whatever its own display.
        if inputs.run_mode == RunMode::PerformHiddenLayout {
            self.tree.nodes[usize::from(node_id)].final_layout = Layout::with_order(0);
            return compute_hidden_layout(self, node_id);
        }
        compute_cached_layout(self, node_id, inputs, |view, node_id, inputs| {
            let node = &view.tree.nodes[usize::from(node_id)];
            let (display, has_children) = (node.style.display, !node.children.is_empty());
            let mut output = match (display, has_children) {
                (Display::None, _) => compute_hidden_layout(view, node_id),
                (Display::Block, true) => compute_block_layout(view, node_id, inputs, block_ctx),
                (Display::FlowRoot, true) => compute_block_layout(view, node_id, inputs, None),
                (Display::Flex, true) => compute_flexbox_layout(view, node_id, inputs),
                (Display::Grid, true) => compute_grid_layout(view, node_id, inputs),
                (_, false) => {
                    let node = &mut view.tree.nodes[usize::from(node_id)];
                    (view.measure)(inputs, node_id, node.context.as_mut(), &node.style, &view.tree.calcs)
                }
            };
            // Out-of-flow boxes whose containing block is this node are laid out here. Measure passes skip this.
            if inputs.run_mode == RunMode::PerformLayout {
                compute_oof_layout(view, node_id, &mut output);
            }
            output
        })
    }
}

impl<C, M> TraversePartialTree for View<'_, C, M>
where
    M: FnMut(LayoutInput, NodeId, Option<&mut C>, &Style, &[(f32, f32)]) -> LayoutOutput,
{
    type ChildIter<'a>
        = std::iter::Copied<std::slice::Iter<'a, NodeId>>
    where
        Self: 'a;

    fn child_ids(&self, parent_node_id: NodeId) -> Self::ChildIter<'_> {
        self.tree.nodes[usize::from(parent_node_id)].children.iter().copied()
    }

    fn child_count(&self, parent_node_id: NodeId) -> usize {
        self.tree.nodes[usize::from(parent_node_id)].children.len()
    }

    fn get_child_id(&self, parent_node_id: NodeId, child_index: usize) -> NodeId {
        self.tree.nodes[usize::from(parent_node_id)].children[child_index]
    }
}

impl<C, M> TraverseTree for View<'_, C, M> where
    M: FnMut(LayoutInput, NodeId, Option<&mut C>, &Style, &[(f32, f32)]) -> LayoutOutput
{
}

impl<C, M> LayoutPartialTree for View<'_, C, M>
where
    M: FnMut(LayoutInput, NodeId, Option<&mut C>, &Style, &[(f32, f32)]) -> LayoutOutput,
{
    type CoreContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;

    type CustomIdent = String;

    fn get_core_container_style(&self, node_id: NodeId) -> Self::CoreContainerStyle<'_> {
        &self.tree.nodes[usize::from(node_id)].style
    }

    fn resolve_calc_value(&self, val: CalcHandle, basis: f32) -> f32 {
        calc_value(&self.tree.calcs, val, basis)
    }

    fn set_unrounded_layout(&mut self, node_id: NodeId, layout: &Layout) {
        let node = &mut self.tree.nodes[usize::from(node_id)];
        match &mut node.second {
            Some(second) if self.tree.in_second => second.unrounded = *layout,
            _ => node.unrounded = *layout,
        }
    }

    fn compute_child_layout(&mut self, node_id: NodeId, inputs: LayoutInput) -> LayoutOutput {
        self.compute_child(node_id, inputs, None)
    }
}

impl<C, M> LayoutContainingBlock for View<'_, C, M>
where
    M: FnMut(LayoutInput, NodeId, Option<&mut C>, &Style, &[(f32, f32)]) -> LayoutOutput,
{
    type OofItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_oof_item_style(&self, node_id: NodeId) -> Self::OofItemStyle<'_> {
        &self.tree.nodes[usize::from(node_id)].style
    }

    fn clear_hoisted_children(&mut self, node_id: NodeId) {
        self.tree.nodes[usize::from(node_id)].hoisted.clear();
    }

    fn add_hoisted_children(&mut self, node_id: NodeId, hoisted: &[NodeId]) {
        self.tree.nodes[usize::from(node_id)].hoisted.extend_from_slice(hoisted);
    }
}

impl<C, M> CacheTree for View<'_, C, M>
where
    M: FnMut(LayoutInput, NodeId, Option<&mut C>, &Style, &[(f32, f32)]) -> LayoutOutput,
{
    fn cache_get(&self, node_id: NodeId, input: &LayoutInput) -> Option<LayoutOutput> {
        let node = &self.tree.nodes[usize::from(node_id)];
        match &node.second {
            Some(second) if self.tree.in_second => second.cache.get(input),
            _ => node.cache.get(input),
        }
    }

    fn cache_store(&mut self, node_id: NodeId, input: &LayoutInput, layout_output: LayoutOutput) {
        let node = &mut self.tree.nodes[usize::from(node_id)];
        if input.run_mode == RunMode::PerformLayout {
            node.hands_up = !layout_output.oof_candidates.is_empty();
        }
        match &mut node.second {
            Some(second) if self.tree.in_second => second.cache.store(input, layout_output),
            _ => node.cache.store(input, layout_output),
        }
    }

    fn cache_clear(&mut self, node_id: NodeId) {
        let node = &mut self.tree.nodes[usize::from(node_id)];
        match &mut node.second {
            Some(second) if self.tree.in_second => second.cache.clear(),
            _ => node.cache.clear(),
        };
    }
}

impl<C, M> LayoutBlockContainer for View<'_, C, M>
where
    M: FnMut(LayoutInput, NodeId, Option<&mut C>, &Style, &[(f32, f32)]) -> LayoutOutput,
{
    type BlockContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type BlockItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_block_container_style(&self, node_id: NodeId) -> Self::BlockContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_block_child_style(&self, child_node_id: NodeId) -> Self::BlockItemStyle<'_> {
        self.get_core_container_style(child_node_id)
    }

    fn compute_block_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: LayoutInput,
        block_ctx: Option<&mut taffy::BlockContext<'_>>,
    ) -> LayoutOutput {
        self.compute_child(node_id, inputs, block_ctx)
    }
}

impl<C, M> LayoutFlexboxContainer for View<'_, C, M>
where
    M: FnMut(LayoutInput, NodeId, Option<&mut C>, &Style, &[(f32, f32)]) -> LayoutOutput,
{
    type FlexboxContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type FlexboxItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_flexbox_container_style(&self, node_id: NodeId) -> Self::FlexboxContainerStyle<'_> {
        &self.tree.nodes[usize::from(node_id)].style
    }

    fn get_flexbox_child_style(&self, child_node_id: NodeId) -> Self::FlexboxItemStyle<'_> {
        &self.tree.nodes[usize::from(child_node_id)].style
    }
}

impl<C, M> LayoutGridContainer for View<'_, C, M>
where
    M: FnMut(LayoutInput, NodeId, Option<&mut C>, &Style, &[(f32, f32)]) -> LayoutOutput,
{
    type GridContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type GridItemStyle<'a>
        = &'a Style
    where
        Self: 'a;

    fn get_grid_container_style(&self, node_id: NodeId) -> Self::GridContainerStyle<'_> {
        &self.tree.nodes[usize::from(node_id)].style
    }

    fn get_grid_child_style(&self, child_node_id: NodeId) -> Self::GridItemStyle<'_> {
        &self.tree.nodes[usize::from(child_node_id)].style
    }
}

#[cfg(test)]
mod cache_path_tests {
    use super::*;

    fn sized(width: f32, height: f32) -> Style {
        Style {
            size: Size { width: Dimension::length(width), height: Dimension::length(height) },
            ..Default::default()
        }
    }

    /// root > [a > c, b], laid out once, with the ids of each box. `c` is half of `a` wide, so it follows `a` when `a` changes.
    fn laid_out_once() -> (CalcTree<()>, [NodeId; 4]) {
        let mut tree = CalcTree::new();
        let half = Style {
            size: Size { width: Dimension::percent(0.5), height: Dimension::length(20.0) },
            ..Default::default()
        };
        let c = tree.new_leaf(half).unwrap();
        let a = tree.new_with_children(sized(100.0, 40.0), &[c]).unwrap();
        let b = tree.new_leaf(sized(100.0, 40.0)).unwrap();
        let root = tree.new_with_children(sized(300.0, 300.0), &[a, b]).unwrap();
        tree.compute_layout(root, Size { width: AvailableSpace::Definite(300.0), height: AvailableSpace::Definite(300.0) }).unwrap();
        (tree, [root, a, b, c])
    }

    /// The position and size of each box, for comparing two layouts.
    fn boxes(tree: &CalcTree<()>, ids: &[NodeId; 4]) -> Vec<[f32; 4]> {
        ids.iter()
            .map(|id| {
                let l = tree.layout(*id).unwrap();
                [l.location.x, l.location.y, l.size.width, l.size.height]
            })
            .collect()
    }

    /// Changing `target` and laying out again gives the same boxes whether the path to it or every cache is cleared.
    fn path_and_full_clears_agree(target: usize) {
        let resized = |tree: &mut CalcTree<()>, ids: &[NodeId; 4]| {
            let (id, style) = match target {
                1 => (ids[1], sized(120.0, 60.0)),
                _ => (ids[3], sized(70.0, 30.0)),
            };
            tree.set_style(id, style).unwrap();
        };
        let available = Size { width: AvailableSpace::Definite(300.0), height: AvailableSpace::Definite(300.0) };

        let (mut by_path, ids) = laid_out_once();
        resized(&mut by_path, &ids);
        by_path.clear_caches_above(ids[target]);
        by_path.compute_layout(ids[0], available).unwrap();

        let (mut by_all, ids) = laid_out_once();
        resized(&mut by_all, &ids);
        // Clearing the path of every box clears every box's cache.
        for id in ids {
            by_all.clear_caches_above(id);
        }
        by_all.compute_layout(ids[0], available).unwrap();

        let (before, _) = laid_out_once();
        let after = boxes(&by_path, &ids);
        assert_eq!(after, boxes(&by_all, &ids));
        if target == 1 {
            // The percent child follows its resized parent: 50% of 120.
            assert_eq!(after[3][2], 60.0);
        }
        assert_ne!(after, boxes(&before, &ids), "the change must move a box, or the check proves nothing");
    }

    #[test]
    fn clearing_the_path_to_a_resized_box_lays_out_as_clearing_everything_does() {
        path_and_full_clears_agree(1);
    }

    #[test]
    fn clearing_the_path_to_a_resized_child_lays_out_as_clearing_everything_does() {
        path_and_full_clears_agree(3);
    }
}
