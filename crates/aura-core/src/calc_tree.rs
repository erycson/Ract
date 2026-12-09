//! A Taffy tree that resolves calc() exactly.
//!
//! `TaffyTree` resolves every calc() to 0. This tree keeps each calc() as a (percent, px) pair and resolves it
//! when taffy asks, against the basis taffy gives that property. The traits and the dispatch mirror the view
//! `TaffyTree` uses internally, with calc resolution added. A tree is laid out once.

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
}

/// A taffy tree whose calc() values are resolved during layout. `C` is the context a measure function receives.
pub(crate) struct CalcTree<C> {
    nodes: Vec<Node<C>>,
    calcs: CalcTable,
}

impl<C> CalcTree<C> {
    pub(crate) fn new() -> Self {
        Self { nodes: Vec::new(), calcs: Vec::new() }
    }

    /// A handle for `pct`% + `px` to put in a style. Taffy needs it non-zero with its low 3 bits clear.
    pub(crate) fn calc(&mut self, pct: f32, px: f32) -> CalcHandle {
        self.calcs.push((pct / 100.0, px));
        CalcHandle::from_bits((self.calcs.len() as u64) << 3)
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
            self.nodes[usize::from(node)].cache.clear();
            at = self.nodes[usize::from(node)].parent;
        }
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
        for node in view.tree.nodes.iter_mut() {
            node.final_layout = node.unrounded;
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
        self.tree.nodes[usize::from(node_id)].unrounded = *layout;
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
        self.tree.nodes[usize::from(node_id)].cache.get(input)
    }

    fn cache_store(&mut self, node_id: NodeId, input: &LayoutInput, layout_output: LayoutOutput) {
        self.tree.nodes[usize::from(node_id)].cache.store(input, layout_output)
    }

    fn cache_clear(&mut self, node_id: NodeId) {
        self.tree.nodes[usize::from(node_id)].cache.clear();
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
