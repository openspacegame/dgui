//! A GUI built from a fresh frame tree on every render cycle.
//!
//! Each frame, your code builds the whole UI as a tree of [`Frame`]s. dgui lays
//! the tree out with flexbox ([Taffy](https://docs.rs/taffy)), draws it with
//! [egui](https://docs.rs/egui), runs the callbacks it collected, and throws the
//! tree away. Keyed state persists, and unchanged layout geometry is reused after
//! validating the current tree and its intrinsic measurements.
//!
//! # Example
//!
//! ```no_run
//! use dgui::{Align, Dgui, Direction, Frame, button};
//!
//! struct App {
//!     gui: Dgui,
//! }
//!
//! impl eframe::App for App {
//!     fn ui(&mut self, host: &mut egui::Ui, _frame: &mut eframe::Frame) {
//!         self.gui.show(host, |ui| {
//!             let count = ui.state("count", || 0);
//!             ui.add(
//!                 Frame::new()
//!                     .direction(Direction::Row)
//!                     .align(Align::Center)
//!                     .gap(12.0)
//!                     .children(move |ui| {
//!                         ui.add(button("−").on_click(move || count.update(|n| *n -= 1)));
//!                         ui.add(Frame::text(format!("Count: {}", count.get())));
//!                         ui.add(button("+").on_click(move || count.update(|n| *n += 1)));
//!                     }),
//!             );
//!         });
//!     }
//! }
//!
//! fn main() -> eframe::Result {
//!     eframe::run_native(
//!         "counter",
//!         eframe::NativeOptions::default(),
//!         Box::new(|_| {
//!             Ok(Box::new(App { gui: Dgui::new() }))
//!         }),
//!     )
//! }
//! ```
//!
//! # Concepts
//!
//! - **Everything is a [`Frame`].** Containers, [text](Frame::text),
//!   [buttons](button), [text inputs](text_input), [custom
//!   canvases](Frame::canvas) and [virtual lists](crate::VirtualList) are all
//!   frames, and all share the same [`Style`] and event methods.
//! - **Building happens before drawing.** [`Ui::add`] runs a frame's
//!   [`children`](Frame::children) closure immediately, so the complete tree
//!   exists before layout. Measurement and painting come later.
//! - **Callbacks run after drawing.** [`Frame::on_click`] and friends fire once
//!   the whole tree has been laid out and painted, so the tree never changes
//!   while it is being built or drawn. State they write is seen the next time
//!   the tree is built.
//! - **State is keyed, not retained.** [`Ui::state`] returns a [`State`] handle
//!   owned by the enclosing [`Ui::scope`]. A scope absent from every pass of a
//!   drawn frame unmounts when the runtime next begins a frame.
//!
//! # Layout
//!
//! Frames use CSS flex defaults with a border-box reset: rows, automatic
//! minimum sizes, visible overflow, and zero spacing. See [`Style`] and [`Text`].
//! `Dgui::show` supplies a full-size column host; `show_styled` chooses the host.
//!
//! # Requirements
//!
//! - Call `show` at most once per [`Dgui`] per egui pass, with a finite host
//!   rectangle.
#![warn(missing_docs)]

mod builtins;
mod canvas;
mod frame;
mod scroll;
mod state;
mod style;
mod tasks;
mod text;
mod virtual_list;
pub use builtins::{button, text_input};
pub use canvas::{AvailableSpace, Canvas, MeasureInput};
use frame::Events;
pub use frame::Frame;
pub use scroll::ScrollInfo;
pub use state::{State, StateRead};
pub use style::{
    Align, AlignContent, BoxSizing, Color, Direction, Justify, Length, Overflow, Style,
};
pub use tasks::Tasks;
pub use text::{OverflowWrap, Text, TextAlign, TextOverflow, TextSpan, WhiteSpace};
pub use virtual_list::VirtualList;

use ahash::{AHashMap as HashMap, AHashSet as HashSet};
use canvas::CanvasContent;
use egui::Rect;
use state::Scope;
use std::{
    hash::{Hash, Hasher},
    sync::atomic::{AtomicU64, Ordering},
};
use taffy::{AvailableSpace as TaffyAvailableSpace, Size, TaffyTree};

type Callback<'a> = Box<dyn FnOnce() + 'a>;
type PortalHost<'a> = Box<dyn FnOnce(&egui::Context, Portal<'_, 'a>) + 'a>;
type ScopePath = Vec<u64>;

struct PortalNode<'a> {
    id: egui::Id,
    nodes: Vec<FrameNode<'a>>,
    portals: Vec<PortalNode<'a>>,
    host: PortalHost<'a>,
}

/// Draws a deferred portal subtree into an independent egui host, such as a
/// floating window or modal.
///
/// Passed to the `host` closure of [`Ui::portal`]. Call [`show`](Self::show)
/// inside the target egui host to lay out and paint the subtree; drop `Portal`
/// without calling `show` to skip drawing, callbacks, and nested portals for
/// this frame.
pub struct Portal<'a, 'frame> {
    id: egui::Id,
    nodes: Vec<FrameNode<'frame>>,
    portals: Vec<PortalNode<'frame>>,
    caches: &'a mut HashMap<egui::Id, LayoutCache>,
    drawn_portals: &'a mut HashSet<egui::Id>,
    callbacks: &'a mut Vec<Callback<'frame>>,
}

impl Portal<'_, '_> {
    /// Lays out and paints the portal subtree into `host`, collecting event
    /// callbacks into the enclosing [`Dgui`] pass and invoking nested portals.
    ///
    /// # Panics
    ///
    /// If `host`'s available rectangle is infinite.
    pub fn show(mut self, host: &mut egui::Ui) {
        let root_rect = host.available_rect_before_wrap();
        assert!(
            root_rect.is_finite(),
            "dgui requires a finite host rectangle"
        );
        if !host.is_enabled() {
            for node in &mut self.nodes {
                node.enabled = false;
            }
        }
        self.drawn_portals.insert(self.id);
        let cache = self.caches.entry(self.id).or_default();
        let mut layout = TaffyTree::new();
        layout.disable_rounding();
        let mut ids = Vec::new();
        let size = [root_rect.width(), root_rect.height()];
        let layouts =
            compute_or_reuse_layout(cache, size, &self.nodes, host.ctx(), &mut layout, &mut ids);
        let mut drawing = scroll::Drawing {
            nodes: &mut self.nodes,
            layouts,
            layout: &mut layout,
            ids: &mut ids,
            reflows: &mut cache.reflows,
            callbacks: self.callbacks,
            #[cfg(test)]
            rectangles: Vec::new(),
        };
        let painted_root = drawing.draw(host, 0, root_rect.min, host.clip_rect());
        host.advance_cursor_after_rect(painted_root);
        let ctx = host.ctx().clone();
        draw_portals(
            &ctx,
            self.portals,
            self.caches,
            self.drawn_portals,
            self.callbacks,
        );
    }
}

fn draw_portals<'frame>(
    ctx: &egui::Context,
    portals: Vec<PortalNode<'frame>>,
    caches: &mut HashMap<egui::Id, LayoutCache>,
    drawn_portals: &mut HashSet<egui::Id>,
    callbacks: &mut Vec<Callback<'frame>>,
) {
    for portal in portals {
        let handle = Portal {
            id: portal.id,
            nodes: portal.nodes,
            portals: portal.portals,
            caches,
            drawn_portals,
            callbacks,
        };
        (portal.host)(ctx, handle);
    }
}

#[derive(Default)]
enum Content<'a> {
    #[default]
    Empty,
    Canvas(CanvasContent<'a>),
    Text(Text),
}

struct FrameNode<'a> {
    id: egui::Id,
    children: Vec<usize>,
    style: Style,
    follow_scroll_end: [bool; 2],
    content: Content<'a>,
    events: Events<'a>,
    clickable: bool,
    focusable: bool,
    enabled: bool,
    sense: Option<egui::Sense>,
    accessibility_label: Option<String>,
}
impl FrameNode<'_> {
    fn layout_only(&self) -> bool {
        matches!(self.content, Content::Empty)
            && self.events.click.is_none()
            && self.events.hover.is_none()
            && self.events.focus.is_none()
            && self.events.blur.is_none()
            && self.events.response.is_none()
            && !self.clickable
            && !self.focusable
            && self.sense.is_none()
            && self.accessibility_label.is_none()
            && self.style.background.is_none()
            && self.style.hover_background.is_none()
            && self.style.active_background.is_none()
            && self.style.focus_background.is_none()
            && self.style.border_width == 0.0
    }
}

struct Build<'a> {
    context: egui::Context,
    nodes: Vec<FrameNode<'a>>,
    portals: Vec<PortalNode<'a>>,
    visited: HashSet<ScopePath>,
    state_keys: HashSet<(u64, u64)>,
    ordinals: HashMap<ScopePath, u64>,
}

/// Builder for the frame tree, passed to [`Dgui::show`] and to every
/// [`Frame::children`] closure.
///
/// A `Ui` adds children to one parent frame and declares state in one keyed
/// scope. Container closures run immediately; event callbacks run after the
/// whole tree has been laid out and drawn.
///
/// `'frame` is the lifetime of the tree itself: closures given to frames may
/// borrow anything that outlives the call to [`Dgui::show`].
pub struct Ui<'a, 'frame> {
    build: &'a mut Build<'frame>,
    scopes: &'a mut HashMap<ScopePath, Scope>,
    next_mount: &'a mut u64,
    runtime_id: u64,
    path: ScopePath,
    parent: usize,
}
impl<'frame> Ui<'_, 'frame> {
    /// Returns the [`Tasks`] handle of the current scope, for running async
    /// work that is cancelled when the scope unmounts.
    pub fn tasks(&mut self) -> Tasks {
        self.scopes
            .get_mut(&self.path)
            .unwrap()
            .tasks
            .get_or_insert_with(|| tasks::TaskSet::new(self.build.context.clone()))
            .handle()
    }

    /// Adds a container with the given style and builds its children now.
    ///
    /// Equivalent to `ui.add(Frame::new().style(style).children(children))`,
    /// except that `children` need not be `'frame`, so it can borrow locals.
    /// The children stay in the current state scope.
    pub fn frame(&mut self, style: Style, children: impl FnOnce(&mut Ui<'_, 'frame>)) {
        let parent = self.push(Frame::new().style(style));
        children(&mut Ui {
            build: self.build,
            scopes: self.scopes,
            next_mount: self.next_mount,
            runtime_id: self.runtime_id,
            path: self.path.clone(),
            parent,
        });
    }
    /// Appends `frame` as the next child of the current parent.
    ///
    /// If the frame has [`children`](Frame::children), that closure runs now,
    /// before this call returns and before any layout or interaction.
    pub fn add(&mut self, mut frame: Frame<'frame>) {
        let children = frame.children.take();
        let parent = self.push(frame);
        if let Some(children) = children {
            children(&mut Ui {
                build: self.build,
                scopes: self.scopes,
                next_mount: self.next_mount,
                runtime_id: self.runtime_id,
                path: self.path.clone(),
                parent,
            });
        }
    }

    /// Declares an independent subtree rendered into a caller-provided egui host
    /// (such as a floating window or modal) without adding a layout child to the
    /// enclosing frame.
    ///
    /// `children` runs immediately during build so it can borrow short-lived
    /// locals such as [`StateRead`](crate::StateRead) guards. `host` runs after
    /// the enclosing tree finishes drawing and before event callbacks run,
    /// receiving a [`Portal`] that lays out and paints the subtree when
    /// [`Portal::show`] is called.
    pub fn portal(
        &mut self,
        style: Style,
        host: impl FnOnce(&egui::Context, Portal<'_, 'frame>) + 'frame,
        children: impl FnOnce(&mut Ui<'_, 'frame>),
    ) {
        let ordinal = self.build.ordinals.entry(self.path.clone()).or_default();
        let id = egui::Id::new((self.runtime_id, self.scopes[&self.path].mount, *ordinal));
        *ordinal += 1;

        let root = FrameNode {
            id: id.with("root"),
            children: Vec::new(),
            style,
            follow_scroll_end: [false; 2],
            content: Content::Empty,
            events: Events::default(),
            clickable: false,
            focusable: false,
            enabled: true,
            sense: None,
            accessibility_label: None,
        };
        let parent_nodes = std::mem::replace(&mut self.build.nodes, vec![root]);
        let parent_portals = std::mem::take(&mut self.build.portals);

        let mut child = Ui {
            build: self.build,
            scopes: self.scopes,
            next_mount: self.next_mount,
            runtime_id: self.runtime_id,
            path: self.path.clone(),
            parent: 0,
        };
        children(&mut child);

        let portal_nodes = std::mem::replace(&mut self.build.nodes, parent_nodes);
        let nested_portals = std::mem::replace(&mut self.build.portals, parent_portals);
        self.build.portals.push(PortalNode {
            id,
            nodes: portal_nodes,
            portals: nested_portals,
            host: Box::new(host),
        });
    }

    /// Builds `children` inside a keyed component scope. The scope adds no
    /// frame of its own; its children join the current parent.
    ///
    /// A scope owns the [`State`]s declared in it and its [`Tasks`]. It is
    /// identified by its key path from the root, so it keeps that state across
    /// frames even if it moves among its siblings. A scope that isn't built
    /// during any pass of a drawn frame unmounts before the next frame's build.
    ///
    /// Scopes also anchor widget identity: frames are identified by their
    /// order within their scope, so wrapping list items in keyed scopes keeps
    /// focus and scroll positions attached to the right item.
    ///
    /// # Panics
    ///
    /// If two sibling scopes in one draw use the same key.
    ///
    /// # Example
    ///
    /// ```
    /// # fn build(ui: &mut dgui::Ui<'_, '_>, users: &[(u64, String)]) {
    /// for (id, name) in users {
    ///     ui.scope(id, |ui| {
    ///         let draft = ui.state("draft", || name.clone());
    ///         ui.add(dgui::text_input(draft));
    ///     });
    /// }
    /// # }
    /// ```
    pub fn scope(&mut self, key: impl Hash, children: impl FnOnce(&mut Ui<'_, 'frame>)) {
        let mut path = self.path.clone();
        path.push(hash(key));
        assert!(
            self.build.visited.insert(path.clone()),
            "dgui: duplicate sibling scope key"
        );
        self.scopes.entry(path.clone()).or_insert_with(|| {
            *self.next_mount += 1;
            Scope::new(*self.next_mount)
        });
        let mut child = Ui {
            build: self.build,
            scopes: self.scopes,
            next_mount: self.next_mount,
            runtime_id: self.runtime_id,
            path,
            parent: self.parent,
        };
        children(&mut child);
    }
    /// Declares state local to the current scope and returns its handle.
    ///
    /// The first time `key` is declared in a mounted scope, `init` creates the
    /// value; later frames return the same value and don't call `init`. The
    /// value is dropped when the scope unmounts. State declared outside any
    /// [`scope`](Self::scope) lives as long as the [`Dgui`].
    ///
    /// Declare each key once per scope per draw. To use the state elsewhere,
    /// pass the `Copy` handle along instead of declaring it again.
    ///
    /// # Panics
    ///
    /// If `key` was already declared in this scope during this draw, or was
    /// declared earlier with a different type `T`.
    #[track_caller]
    pub fn state<T: Send + Sync + 'static>(
        &mut self,
        key: impl Hash,
        init: impl FnOnce() -> T,
    ) -> State<T> {
        let key = hash(key);
        assert!(
            self.build
                .state_keys
                .insert((self.scopes[&self.path].mount, key)),
            "dgui: duplicate state key in the same scope during one draw; pass the State handle instead"
        );
        self.scopes.get_mut(&self.path).unwrap().state(key, init)
    }
    fn push(&mut self, frame: Frame<'frame>) -> usize {
        let ordinal = self.build.ordinals.entry(self.path.clone()).or_default();
        let id = egui::Id::new((self.runtime_id, self.scopes[&self.path].mount, *ordinal));
        *ordinal += 1;
        let index = self.build.nodes.len();
        self.build.nodes.push(FrameNode {
            id,
            children: Vec::new(),
            style: frame.style,
            follow_scroll_end: frame.follow_scroll_end,
            content: frame.content,
            events: frame.events,
            clickable: frame.clickable,
            focusable: frame.focusable,
            enabled: self.build.nodes[self.parent].enabled && !frame.disabled,
            sense: frame.sense,
            accessibility_label: frame.accessibility_label,
        });
        self.build.nodes[self.parent].children.push(index);
        index
    }
}
fn hash(key: impl Hash) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

/// A dgui runtime: holds the persistent state of one tree and draws it into
/// an egui [`Ui`](egui::Ui).
///
/// Keep one `Dgui` per independent tree, typically as a field of your app.
/// The frame tree and its callbacks are discarded after every call to
/// [`show`](Self::show). State, tasks, and validated layout geometry persist.
/// Dropping the runtime cancels all its tasks and drops all its state.
pub struct Dgui {
    id: u64,
    next_mount: u64,
    layout_cache: LayoutCache,
    portal_caches: HashMap<egui::Id, LayoutCache>,
    frame: Option<u64>,
    scopes: HashMap<ScopePath, Scope>,
    #[cfg(test)]
    last_layout: Vec<(egui::Id, Rect)>,
}
impl Drop for Dgui {
    fn drop(&mut self) {
        // Child tasks can capture ancestor states. Cancel every task before
        // releasing any scope, regardless of the map's destruction order.
        for scope in self.scopes.values_mut() {
            scope.tasks = None;
        }
    }
}
impl Default for Dgui {
    fn default() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            next_mount: 0,
            layout_cache: LayoutCache::default(),
            portal_caches: HashMap::new(),
            frame: None,
            scopes: HashMap::from([(Vec::new(), Scope::new(0))]),
            #[cfg(test)]
            last_layout: Vec::new(),
        }
    }
}
impl Dgui {
    /// Creates a runtime with no state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds, lays out and draws one frame of the tree, then runs callbacks.
    ///
    /// In order, this:
    /// 1. calls `build` to construct the complete tree,
    /// 2. lays it out with a root column that fills the host's available
    ///    rectangle,
    /// 3. draws it into `host`,
    /// 4. runs the event callbacks collected while drawing, and
    /// 5. polls the [`Tasks`] of scopes visited in this pass.
    ///
    /// Call this at most once per runtime per egui pass. Use
    /// [`show_styled`](Self::show_styled) to style or size the root.
    ///
    /// # Panics
    ///
    /// If the host's available rectangle is infinite (e.g. directly inside a scroll area).
    pub fn show<'frame>(&mut self, host: &mut egui::Ui, build: impl FnOnce(&mut Ui<'_, 'frame>)) {
        self.show_styled(
            host,
            Style::column()
                .width(Length::Percent(1.0))
                .height(Length::Percent(1.0)),
            build,
        );
    }

    /// Like [`show`](Self::show), but with `style` on the root frame.
    ///
    /// Percentage sizes are fractions of the host's available rectangle, and
    /// [`Length::Auto`] sizes the root to its content. The host's cursor
    /// advances past the root, so an auto-height root can be followed by
    /// other egui widgets.
    pub fn show_styled<'frame>(
        &mut self,
        host: &mut egui::Ui,
        style: Style,
        build: impl FnOnce(&mut Ui<'_, 'frame>),
    ) {
        let frame = host.ctx().cumulative_frame_nr();
        if self
            .frame
            .replace(frame)
            .is_some_and(|previous| previous != frame)
        {
            // Cancel tasks before releasing any ancestor state they may borrow.
            for scope in self.scopes.values_mut() {
                if !scope.visited {
                    scope.tasks = None;
                }
            }
            self.scopes
                .retain(|_, scope| std::mem::take(&mut scope.visited));
        }
        let root_rect = host.available_rect_before_wrap();
        assert!(
            root_rect.is_finite(),
            "dgui requires a finite host rectangle"
        );
        let mut tree = Build {
            context: host.ctx().clone(),
            nodes: vec![FrameNode {
                id: egui::Id::new((self.id, "root")),
                children: Vec::new(),
                style,
                follow_scroll_end: [false; 2],
                content: Content::Empty,
                events: Events::default(),
                clickable: false,
                focusable: false,
                enabled: host.is_enabled(),
                sense: None,
                accessibility_label: None,
            }],
            portals: Vec::new(),
            visited: HashSet::from([Vec::new()]),
            state_keys: HashSet::new(),
            ordinals: HashMap::new(),
        };
        let mut builder = Ui {
            build: &mut tree,
            scopes: &mut self.scopes,
            next_mount: &mut self.next_mount,
            runtime_id: self.id,
            path: Vec::new(),
            parent: 0,
        };
        build(&mut builder);

        // Taffy remains local because its nodes are not Send. The cache owns
        // only geometry and the inputs that justify reusing it.
        let mut layout = TaffyTree::new();
        // Preserve fractional UI points so measured text does not wrap again
        // after layout. egui handles physical-pixel rasterization.
        layout.disable_rounding();
        let mut ids = Vec::new();
        let size = [root_rect.width(), root_rect.height()];
        let layouts = compute_or_reuse_layout(
            &mut self.layout_cache,
            size,
            &tree.nodes,
            host.ctx(),
            &mut layout,
            &mut ids,
        );
        let mut callbacks: Vec<Callback<'frame>> = Vec::new();
        let mut drawing = scroll::Drawing {
            nodes: &mut tree.nodes,
            layouts,
            layout: &mut layout,
            ids: &mut ids,
            reflows: &mut self.layout_cache.reflows,
            callbacks: &mut callbacks,
            #[cfg(test)]
            rectangles: Vec::new(),
        };
        let painted_root = drawing.draw(host, 0, root_rect.min, host.clip_rect());
        #[cfg(test)]
        {
            self.last_layout = drawing.rectangles;
        }
        host.advance_cursor_after_rect(painted_root);
        let mut drawn_portals = HashSet::new();
        draw_portals(
            host.ctx(),
            tree.portals,
            &mut self.portal_caches,
            &mut drawn_portals,
            &mut callbacks,
        );
        self.portal_caches
            .retain(|id, _| drawn_portals.contains(id));
        for callback in callbacks {
            callback();
        }
        for path in tree.visited {
            let scope = self.scopes.get_mut(&path).unwrap();
            scope.visited = true;
            if let Some(tasks) = &mut scope.tasks {
                tasks.poll();
            }
        }
    }

    pub(crate) fn root_child_heights(&self) -> Vec<f32> {
        let Some(root) = self.layout_cache.nodes.first() else {
            return Vec::new();
        };
        root.children
            .iter()
            .map(|&index| self.layout_cache.layouts[index].size.height)
            .collect()
    }
}

#[derive(Default)]
struct LayoutCache {
    size: [f32; 2],
    nodes: Vec<LayoutInput>,
    measurements: Vec<Measurement>,
    layouts: Vec<taffy::Layout>,
    reflows: Vec<ScrollLayout>,
    typography: Option<Typography>,
}

fn compute_or_reuse_layout(
    cache: &mut LayoutCache,
    size: [f32; 2],
    nodes: &[FrameNode<'_>],
    context: &egui::Context,
    layout: &mut TaffyTree<usize>,
    ids: &mut Vec<taffy::NodeId>,
) -> Vec<taffy::Layout> {
    if let Some(layouts) = cache.reuse(size, nodes, context) {
        return layouts;
    }
    *ids = layout_nodes(layout, nodes);
    let mut measurements = Vec::new();
    compute_layout(
        layout,
        ids[0],
        Size {
            width: TaffyAvailableSpace::Definite(size[0]),
            height: TaffyAvailableSpace::Definite(size[1]),
        },
        nodes,
        context,
        Some(&mut measurements),
    );
    let layouts: Vec<_> = ids.iter().map(|&id| *layout.layout(id).unwrap()).collect();
    *cache = LayoutCache {
        size,
        nodes: nodes
            .iter()
            .map(|node| LayoutInput {
                style: node.style.clone(),
                children: node.children.clone(),
                text: match &node.content {
                    Content::Text(text) => Some(text.clone()),
                    _ => None,
                },
            })
            .collect(),
        measurements,
        layouts: layouts.clone(),
        reflows: Vec::new(),
        typography: Some(Typography::new(context)),
    };
    layouts
}

impl LayoutCache {
    fn reuse(
        &self,
        size: [f32; 2],
        nodes: &[FrameNode<'_>],
        context: &egui::Context,
    ) -> Option<Vec<taffy::Layout>> {
        if self.size != size
            || self.nodes.len() != nodes.len()
            || self
                .nodes
                .iter()
                .zip(nodes)
                .any(|(input, node)| input.style != node.style || input.children != node.children)
        {
            return None;
        }
        let same_typography = self
            .typography
            .as_ref()
            .is_some_and(|old| old.matches(context));
        // Text has explicit inputs. An unchanged leaf under the same typography
        // keeps its measurements; canvas closures still need to be evaluated.
        for measurement in self
            .measurements
            .iter()
            .chain(self.reflows.iter().flat_map(|reflow| &reflow.measurements))
        {
            if same_typography
                && let Content::Text(text) = &nodes[measurement.index].content
                && self.nodes[measurement.index].text.as_ref() == Some(text)
            {
                continue;
            }
            if measure(
                &nodes[measurement.index],
                context,
                measurement.known,
                measurement.available,
            ) != measurement.result
            {
                return None;
            }
        }
        Some(self.layouts.clone())
    }
}

struct LayoutInput {
    style: Style,
    children: Vec<usize>,
    text: Option<Text>,
}

#[derive(Clone)]
pub(crate) struct Typography {
    style: std::sync::Arc<egui::Style>,
    definitions: egui::FontDefinitions,
    options: egui::epaint::text::TextOptions,
    pixels_per_point: f32,
}

impl Typography {
    pub(crate) fn new(context: &egui::Context) -> Self {
        let (definitions, options) =
            context.fonts(|fonts| (fonts.definitions().clone(), *fonts.options()));
        Self {
            style: context.global_style(),
            definitions,
            options,
            pixels_per_point: context.pixels_per_point(),
        }
    }

    pub(crate) fn matches(&self, context: &egui::Context) -> bool {
        let style = context.global_style();
        if self.pixels_per_point != context.pixels_per_point()
            || self.style.text_styles != style.text_styles
            || self.style.override_font_id != style.override_font_id
            || self.style.override_text_style != style.override_text_style
            || self.style.visuals.text_color() != style.visuals.text_color()
        {
            return false;
        }
        context.fonts(|fonts| {
            let definitions = fonts.definitions();
            self.options == *fonts.options()
                && self.definitions.families == definitions.families
                && self.definitions.font_data.len() == definitions.font_data.len()
                && self
                    .definitions
                    .font_data
                    .iter()
                    .zip(&definitions.font_data)
                    .all(|((old_name, old_data), (name, data))| {
                        old_name == name && std::sync::Arc::ptr_eq(old_data, data)
                    })
        })
    }
}

struct Measurement {
    index: usize,
    known: Size<Option<f32>>,
    available: Size<TaffyAvailableSpace>,
    result: Size<f32>,
}

struct ScrollLayout {
    root: usize,
    size: egui::Vec2,
    layouts: Vec<(usize, taffy::Layout)>,
    measurements: Vec<Measurement>,
}

fn layout_nodes(layout: &mut TaffyTree<usize>, nodes: &[FrameNode<'_>]) -> Vec<taffy::NodeId> {
    let ids: Vec<_> = nodes
        .iter()
        .enumerate()
        .map(|(index, node)| {
            layout
                .new_leaf_with_context(node.style.taffy(), index)
                .unwrap()
        })
        .collect();
    for (index, node) in nodes.iter().enumerate() {
        let children: Vec<_> = node.children.iter().map(|&child| ids[child]).collect();
        layout.set_children(ids[index], &children).unwrap();
    }
    ids
}

// Define the measurement closure outside generic UI builders so Taffy's layout
// algorithms share one specialization across windows and scroll reflows.
fn compute_layout(
    layout: &mut TaffyTree<usize>,
    root: taffy::NodeId,
    available: Size<TaffyAvailableSpace>,
    nodes: &[FrameNode<'_>],
    context: &egui::Context,
    mut measurements: Option<&mut Vec<Measurement>>,
) {
    layout
        .compute_layout_with_measure(root, available, |known, available, _, node_index, _| {
            let index = node_index.copied().unwrap();
            let result = measure(&nodes[index], context, known, available);
            if let Some(measurements) = &mut measurements {
                measurements.push(Measurement {
                    index,
                    known,
                    available,
                    result,
                });
            }
            result
        })
        .unwrap();
}

fn measure(
    node: &FrameNode<'_>,
    context: &egui::Context,
    known: Size<Option<f32>>,
    available: Size<TaffyAvailableSpace>,
) -> Size<f32> {
    let input = MeasureInput {
        known: [known.width, known.height],
        available: [available.width, available.height].map(|space| match space {
            TaffyAvailableSpace::Definite(value) => AvailableSpace::Definite(value),
            TaffyAvailableSpace::MinContent => AvailableSpace::MinContent,
            TaffyAvailableSpace::MaxContent => AvailableSpace::MaxContent,
        }),
    };
    let natural = match &node.content {
        Content::Empty => [0.0; 2],
        Content::Canvas(canvas) => (canvas.measure)(context, node.id, input),
        Content::Text(text) => text.measure(context, input),
    };
    Size {
        width: known.width.unwrap_or(natural[0]),
        height: known.height.unwrap_or(natural[1]),
    }
}

fn render<'a>(
    host: &mut egui::Ui,
    node: &mut FrameNode<'a>,
    rect: Rect,
    content_rect: Rect,
    parent_clip: Rect,
    clip: Rect,
    callbacks: &mut Vec<Callback<'a>>,
) {
    // Layout traversal still applies bounds, clipping, and disabled state to
    // descendants. An undecorated structural frame needs no egui widget itself.
    if node.layout_only() {
        return;
    }
    // Text and decoration paint into explicit rectangles. Native canvases
    // need their own layout cursor, as do frames changing the enabled state.
    let mut child =
        if matches!(&node.content, Content::Canvas(_)) || !node.enabled || !host.is_enabled() {
            Some(
                host.new_child(
                    egui::UiBuilder::new()
                        .id_salt(node.id)
                        .max_rect(content_rect)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                ),
            )
        } else {
            None
        };
    let restore_clip = child.is_none();
    let ui = child.as_mut().unwrap_or(host);
    let previous_clip = ui.clip_rect();
    ui.set_clip_rect(parent_clip);
    if !node.enabled {
        ui.disable();
    }
    let mut sense = node.sense.unwrap_or_else(egui::Sense::hover);
    if node.events.click.is_some() || node.clickable || node.focusable {
        sense |= egui::Sense::CLICK;
    }
    if node.focusable {
        sense |= egui::Sense::FOCUSABLE;
    }
    let response = ui.interact(rect, node.id.with("frame"), sense);
    if let Some(label) = &node.accessibility_label {
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Other, node.enabled, label)
        });
    }
    let native_previous = ui.ctx().read_response(node.id);
    let hovered = response.hovered() || native_previous.as_ref().is_some_and(|r| r.hovered());
    let focused = response.has_focus() || native_previous.as_ref().is_some_and(|r| r.has_focus());
    let pressed = response.is_pointer_button_down_on()
        || native_previous
            .as_ref()
            .is_some_and(|r| r.is_pointer_button_down_on());
    let background = if pressed {
        node.style.active_background
    } else if hovered {
        node.style.hover_background
    } else if focused {
        node.style.focus_background
    } else {
        None
    };
    if rect.intersects(parent_clip) {
        if let Some(color) = background.or(node.style.background) {
            ui.painter()
                .rect_filled(rect, node.style.corner_radius, color.egui());
        }
        if node.style.border_width > 0.0 {
            ui.painter().rect_stroke(
                rect,
                node.style.corner_radius,
                egui::Stroke::new(node.style.border_width, node.style.border_color.egui()),
                egui::StrokeKind::Inside,
            );
        }
    }
    ui.set_clip_rect(clip);
    if let Content::Text(text) = &node.content {
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), text.value())
        });
        let overflow = node.style.effective_overflow();
        let visible_y = clip.is_positive()
            && content_rect.max.y >= clip.min.y
            && content_rect.min.y <= clip.max.y;
        let visible_x = overflow[0] == Overflow::Visible
            || (content_rect.max.x >= clip.min.x && content_rect.min.x <= clip.max.x);
        if visible_y && visible_x {
            text.paint(ui, content_rect, overflow);
        }
    }
    let mut canvas_context = Canvas {
        ui,
        id: node.id,
        frame_rect: rect,
        content_rect,
        frame_clip: parent_clip.intersect(rect),
        callbacks,
        response: response.clone(),
        content_response: None,
    };
    if let Content::Canvas(canvas) = &mut node.content
        && let Some(paint) = canvas.paint.take()
    {
        paint(&mut canvas_context);
    }
    let content_response = canvas_context.content_response.take();
    let clicked = response.clicked() || content_response.as_ref().is_some_and(|r| r.clicked());
    let hovered = response.hovered() || content_response.as_ref().is_some_and(|r| r.hovered());
    let gained_focus =
        response.gained_focus() || content_response.as_ref().is_some_and(|r| r.gained_focus());
    let lost_focus =
        response.lost_focus() || content_response.as_ref().is_some_and(|r| r.lost_focus());
    let combined = content_response.map_or_else(
        || response.clone(),
        |content| response.clone().union(content),
    );
    for (triggered, callback) in [
        (clicked, &mut node.events.click),
        (hovered, &mut node.events.hover),
        (gained_focus, &mut node.events.focus),
        (lost_focus, &mut node.events.blur),
    ] {
        if triggered
            && node.enabled
            && let Some(callback) = callback.take()
        {
            canvas_context.callbacks.push(callback);
        }
    }
    if let Some(callback) = node.events.response.take() {
        canvas_context
            .callbacks
            .push(Box::new(move || callback(combined)));
    }
    if restore_clip {
        canvas_context.ui.set_clip_rect(previous_clip);
    }
}

#[cfg(test)]
mod tests;
