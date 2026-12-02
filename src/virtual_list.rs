//! Virtual rows with fixed or dynamically measured extents and stable scroll anchoring.

use ahash::{AHashMap, AHashSet};
use std::{
    hash::Hash,
    sync::{Arc, Mutex},
};

use crate::{AvailableSpace, Dgui, Frame, Length, Overflow, Style, Ui};

enum HeightMode {
    Fixed(Vec<f32>),
    Dynamic { count: usize, estimated: f32 },
}

impl HeightMode {
    fn len(&self) -> usize {
        match self {
            Self::Fixed(heights) => heights.len(),
            Self::Dynamic { count, .. } => *count,
        }
    }
}

/// A scrolling viewport that constructs only intersecting rows and overscan.
///
/// Use [`VirtualList::new`] or [`VirtualList::uniform`] when row heights are known
/// upfront (contents are clipped to the declared height), or [`VirtualList::dynamic`]
/// to measure each row's natural height as it enters the viewport and cache it by key.
///
/// Keys identify rows across insertions and sorting. Keep persistent state and
/// tasks in an ancestor scope: rows outside the viewport unmount.
/// Give the resulting frame a bounded height, let it grow in a bounded column,
/// or enable [`auto_height`](Self::auto_height) inside a `max_height`-bounded container.
pub struct VirtualList<'a> {
    mode: HeightMode,
    key: Box<dyn Fn(usize) -> egui::Id + 'a>,
    row: Box<dyn FnMut(&mut Ui<'_, 'a>, usize) + 'a>,
    reveal: Option<egui::Id>,
    header: Option<(f32, Box<dyn FnOnce(&mut Ui<'_, 'a>) + 'a>)>,
    gap: f32,
    follow_end: bool,
    auto_height: bool,
}

impl<'a> VirtualList<'a> {
    /// Declare row heights in logical points. Heights must be positive and finite.
    pub fn new<K: Hash>(
        heights: impl IntoIterator<Item = f32>,
        key: impl Fn(usize) -> K + 'a,
        row: impl FnMut(&mut Ui<'_, 'a>, usize) + 'a,
    ) -> Self {
        let heights: Vec<_> = heights.into_iter().collect();
        assert!(
            heights
                .iter()
                .all(|height| height.is_finite() && *height > 0.0)
        );
        Self {
            mode: HeightMode::Fixed(heights),
            key: Box::new(move |index| egui::Id::new(crate::hash(key(index)))),
            row: Box::new(row),
            reveal: None,
            header: None,
            gap: 0.0,
            follow_end: false,
            auto_height: false,
        }
    }

    /// Construct a list whose rows all have the same declared height.
    pub fn uniform<K: Hash>(
        count: usize,
        height: f32,
        key: impl Fn(usize) -> K + 'a,
        row: impl FnMut(&mut Ui<'_, 'a>, usize) + 'a,
    ) -> Self {
        assert!(height.is_finite() && height > 0.0);
        Self::new(std::iter::repeat_n(height, count), key, row)
    }

    /// Construct a list whose row heights are measured naturally as rows enter the viewport.
    ///
    /// `estimated_height` is used for unmeasured rows until they are laid out; it must
    /// be positive and finite. Cached measurements clear automatically when the viewport
    /// width changes.
    pub fn dynamic<K: Hash>(
        count: usize,
        estimated_height: f32,
        key: impl Fn(usize) -> K + 'a,
        row: impl FnMut(&mut Ui<'_, 'a>, usize) + 'a,
    ) -> Self {
        assert!(estimated_height.is_finite() && estimated_height > 0.0);
        Self {
            mode: HeightMode::Dynamic {
                count,
                estimated: estimated_height,
            },
            key: Box::new(move |index| egui::Id::new(crate::hash(key(index)))),
            row: Box::new(row),
            reveal: None,
            header: None,
            gap: 0.0,
            follow_end: false,
            auto_height: false,
        }
    }

    /// Vertical spacing in logical points inserted between consecutive rows.
    pub fn gap(mut self, gap: f32) -> Self {
        assert!(gap.is_finite() && gap >= 0.0);
        self.gap = gap;
        self
    }

    /// Follow the bottom of the list when already scrolled to the end.
    pub fn follow_end(mut self, enabled: bool) -> Self {
        self.follow_end = enabled;
        self
    }

    /// Report the list's total content height as its intrinsic height instead of `0`,
    /// so it sizes naturally inside an `Auto`-height, `max_height`-bounded container.
    pub fn auto_height(mut self, enabled: bool) -> Self {
        self.auto_height = enabled;
        self
    }

    /// Reveal a row with minimal scrolling. Supply this only for a new request.
    /// An absent key has no effect.
    pub fn reveal(mut self, key: impl Hash) -> Self {
        self.reveal = Some(egui::Id::new(crate::hash(key)));
        self
    }

    /// Prepend content with a declared height inside the same scroll viewport.
    /// A table header then receives exactly the same width as its rows.
    /// The header scrolls with the list and is outside the row index space.
    pub fn header(mut self, height: f32, draw: impl FnOnce(&mut Ui<'_, 'a>) + 'a) -> Self {
        assert!(height.is_finite() && height > 0.0);
        self.header = Some((height, Box::new(draw)));
        self
    }

    /// Build a frame that owns its vertical scroll viewport.
    pub fn frame(mut self) -> Frame<'a> {
        let count = self.mode.len();
        let keys: Vec<_> = (0..count).map(&self.key).collect();
        let header_height = self.header.as_ref().map_or(0.0, |(height, _)| *height);
        let gap = self.gap;
        let auto_height = self.auto_height;
        let follow_end = self.follow_end;

        let measure_keys = keys.clone();
        let measure_mode = match &self.mode {
            HeightMode::Fixed(heights) => HeightMode::Fixed(heights.clone()),
            HeightMode::Dynamic { count, estimated } => HeightMode::Dynamic {
                count: *count,
                estimated: *estimated,
            },
        };

        let mut frame = Frame::canvas_with_id(
            move |ctx, id, input| {
                let width = input.known[0].unwrap_or(match input.available[0] {
                    AvailableSpace::Definite(width) => width,
                    AvailableSpace::MinContent | AvailableSpace::MaxContent => 0.0,
                });
                let height = if auto_height {
                    match &measure_mode {
                        HeightMode::Fixed(heights) => {
                            *offsets_with_gap(heights, gap, header_height).last().unwrap()
                        }
                        HeightMode::Dynamic { estimated, .. } => {
                            let memory_id = id.with("virtual-memory");
                            let total = ctx.data(|data| {
                                data.get_temp::<ListMemory>(memory_id).map(|memory| {
                                    let heights =
                                        resolve_dynamic_heights(&measure_keys, &memory, *estimated);
                                    *offsets_with_gap(&heights, gap, header_height)
                                        .last()
                                        .unwrap()
                                })
                            });
                            total.unwrap_or_else(|| {
                                let heights = vec![*estimated; measure_keys.len()];
                                *offsets_with_gap(&heights, gap, header_height)
                                    .last()
                                    .unwrap()
                            })
                        }
                    }
                } else {
                    0.0
                };
                [width, height]
            },
            move |canvas| {
                let memory_id = canvas.id.with("virtual-memory");
                let mut memory = canvas.ui.ctx().data_mut(|data| {
                    data.remove_temp::<ListMemory>(memory_id)
                        .unwrap_or_default()
                });
                let viewport_height = canvas.content_rect.height();
                let is_dynamic = matches!(self.mode, HeightMode::Dynamic { .. });

                if is_dynamic
                    && let Some(prev_width) = memory.measured_width
                    && (canvas.content_rect.width() - prev_width).abs() > 0.5
                {
                    memory.measured.clear();
                }

                let mut heights = match &self.mode {
                    HeightMode::Fixed(fixed) => fixed.clone(),
                    HeightMode::Dynamic { estimated, .. } => {
                        resolve_dynamic_heights(&keys, &memory, *estimated)
                    }
                };
                let mut offsets = offsets_with_gap(&heights, gap, header_height);
                let total_height = *offsets.last().unwrap();

                let was_at_bottom = if memory.initialized {
                    let prev_total = *memory.offsets.last().unwrap_or(&0.0);
                    memory.top + memory.viewport_height >= prev_total - 1.5
                } else {
                    true
                };

                let pending = memory.pending_offset.take();
                let changed = memory.keys != keys || memory.offsets != offsets;
                let mut top = if let Some(forced) = pending {
                    forced
                } else if follow_end && was_at_bottom && self.reveal.is_none() {
                    (total_height - viewport_height).max(0.0)
                } else if changed {
                    anchored_top(&memory, &keys, &offsets)
                } else {
                    memory.top
                };

                let reveal = self
                    .reveal
                    .and_then(|key| keys.iter().position(|value| *value == key));
                if let Some(index) = reveal {
                    top = reveal_top(top, viewport_height, offsets[index], offsets[index + 1]);
                }
                top = top.clamp(0.0, (total_height - viewport_height).max(0.0));

                let mut scroll = egui::ScrollArea::vertical()
                    .id_salt(canvas.id.with("virtual-scroll"))
                    .min_scrolled_width(0.0)
                    .min_scrolled_height(0.0)
                    .auto_shrink([false, false]);
                let force_scroll = pending.is_some()
                    || changed
                    || reveal.is_some()
                    || (follow_end && was_at_bottom && (top - memory.top).abs() > 0.25)
                    || (top - memory.top).abs() > 0.25;
                if force_scroll {
                    scroll = scroll.vertical_scroll_offset(top);
                }

                let has_header = self.header.is_some();
                let mut rendered_range = 0..0;
                let mut measured_children = Vec::new();
                let mut inner_width = canvas.content_rect.width();

                let output = scroll.show_viewport(canvas.ui, |host, viewport| {
                    inner_width = host.available_width();
                    let range = visible_rows(&offsets, viewport.min.y, viewport.max.y);
                    rendered_range = range.clone();
                    let style = if is_dynamic {
                        Style::column()
                            .width(Length::Percent(1.0))
                            .min_height(total_height)
                    } else {
                        Style::column()
                            .width(Length::Percent(1.0))
                            .height(total_height)
                    };
                    let mut runtime = memory.runtime.lock().unwrap();
                    runtime.show_styled(host, style, |ui| {
                        if let Some((height, header)) = self.header.take() {
                            ui.scope("header", |ui| {
                                ui.frame(
                                    Style::column()
                                        .height(height)
                                        .shrink(0.0)
                                        .overflow(Overflow::Clip),
                                    header,
                                );
                            });
                        }
                        ui.add(
                            Frame::new()
                                .height((offsets[range.start] - header_height).max(0.0))
                                .shrink(0.0),
                        );
                        for index in range.clone() {
                            let trailing_gap = if index + 1 < count { gap } else { 0.0 };
                            ui.scope(keys[index], |ui| {
                                if is_dynamic {
                                    ui.frame(
                                        Style::column()
                                            .width(Length::Percent(1.0))
                                            .margin_bottom(trailing_gap)
                                            .shrink(0.0),
                                        |ui| {
                                            (self.row)(ui, index);
                                        },
                                    );
                                } else {
                                    ui.frame(
                                        Style::column()
                                            .width(Length::Percent(1.0))
                                            .height(heights[index])
                                            .margin_bottom(trailing_gap)
                                            .shrink(0.0)
                                            .overflow(Overflow::Clip),
                                        |ui| {
                                            (self.row)(ui, index);
                                        },
                                    );
                                }
                            });
                        }
                        ui.add(
                            Frame::new()
                                .height((total_height - offsets[range.end]).max(0.0))
                                .shrink(0.0),
                        );
                    });
                    if is_dynamic {
                        measured_children = runtime.root_child_heights();
                    }
                });

                let mut next_top = output.state.offset.y;
                if is_dynamic {
                    if let Some(prev_inner) = memory.measured_inner_width
                        && (inner_width - prev_inner).abs() > 0.5
                    {
                        memory.measured.clear();
                    }
                    memory.measured_width = Some(canvas.content_rect.width());
                    memory.measured_inner_width = Some(inner_width);

                    let row_child_offset = usize::from(has_header) + 1;
                    let mut delta_above = 0.0_f32;
                    let mut any_changed = false;
                    for (offset_idx, row_index) in rendered_range.clone().enumerate() {
                        let Some(&actual) = measured_children.get(row_child_offset + offset_idx)
                        else {
                            continue;
                        };
                        if !actual.is_finite() || actual <= 0.0 {
                            continue;
                        }
                        let prev = heights[row_index];
                        if (actual - prev).abs() > 0.25 {
                            any_changed = true;
                            if offsets[row_index] < next_top {
                                delta_above += actual - prev;
                            }
                            heights[row_index] = actual;
                            memory.measured.insert(keys[row_index], actual);
                        } else if !memory.measured.contains_key(&keys[row_index]) {
                            memory.measured.insert(keys[row_index], actual);
                        }
                    }

                    if memory.measured.len() > keys.len().saturating_mul(2) + 64 {
                        let live: AHashSet<egui::Id> = keys.iter().copied().collect();
                        memory.measured.retain(|key, _| live.contains(key));
                    }

                    if any_changed {
                        let new_offsets = offsets_with_gap(&heights, gap, header_height);
                        let new_total = *new_offsets.last().unwrap();
                        let user_scrolled_up = next_top < top - 1.0;
                        if follow_end && was_at_bottom && !user_scrolled_up && reveal.is_none() {
                            next_top = (new_total - viewport_height).max(0.0);
                            memory.pending_offset = Some(next_top);
                        } else if delta_above.abs() > 0.25 {
                            next_top = (next_top + delta_above)
                                .clamp(0.0, (new_total - viewport_height).max(0.0));
                            memory.pending_offset = Some(next_top);
                        }
                        offsets = new_offsets;
                        canvas.ui.ctx().request_repaint();
                    }
                }

                memory.keys = keys;
                memory.offsets = offsets;
                memory.top = next_top;
                memory.viewport_height = viewport_height;
                memory.initialized = true;
                canvas
                    .ui
                    .ctx()
                    .data_mut(|data| data.insert_temp(memory_id, memory));
            },
        )
        .min_height(0.0)
        .overflow(Overflow::Clip);

        if !auto_height {
            frame = frame.grow(1.0);
        } else {
            frame = frame.shrink(1.0);
        }
        frame
    }
}

#[derive(Clone)]
struct ListMemory {
    runtime: Arc<Mutex<Dgui>>,
    keys: Vec<egui::Id>,
    offsets: Vec<f32>,
    measured: AHashMap<egui::Id, f32>,
    measured_width: Option<f32>,
    measured_inner_width: Option<f32>,
    top: f32,
    viewport_height: f32,
    pending_offset: Option<f32>,
    initialized: bool,
}

impl Default for ListMemory {
    fn default() -> Self {
        Self {
            runtime: Arc::new(Mutex::new(Dgui::new())),
            keys: Vec::new(),
            offsets: vec![0.0],
            measured: AHashMap::new(),
            measured_width: None,
            measured_inner_width: None,
            top: 0.0,
            viewport_height: 0.0,
            pending_offset: None,
            initialized: false,
        }
    }
}

fn resolve_dynamic_heights(keys: &[egui::Id], memory: &ListMemory, estimated: f32) -> Vec<f32> {
    keys.iter()
        .map(|key| memory.measured.get(key).copied().unwrap_or(estimated))
        .collect()
}

fn offsets_with_gap(heights: &[f32], gap: f32, header_height: f32) -> Vec<f32> {
    let mut offsets = Vec::with_capacity(heights.len() + 1);
    offsets.push(header_height);
    for (index, &height) in heights.iter().enumerate() {
        let trailing = if index + 1 < heights.len() { gap } else { 0.0 };
        offsets.push(offsets.last().unwrap() + height + trailing);
    }
    assert!(offsets.last().unwrap().is_finite());
    offsets
}

fn anchored_top(memory: &ListMemory, keys: &[egui::Id], offsets: &[f32]) -> f32 {
    if memory.keys.is_empty() {
        return 0.0;
    }
    let anchor = memory
        .offsets
        .partition_point(|offset| *offset <= memory.top)
        .saturating_sub(1)
        .min(memory.keys.len() - 1);
    if let Some(index) = keys.iter().position(|key| *key == memory.keys[anchor]) {
        return offsets[index]
            + (memory.top - memory.offsets[anchor])
                .max(0.0)
                .min(offsets[index + 1] - offsets[index]);
    }
    let positions: AHashMap<_, _> = keys
        .iter()
        .enumerate()
        .map(|(index, key)| (*key, index))
        .collect();
    for key in memory.keys[..anchor].iter().rev() {
        if let Some(index) = positions.get(key) {
            return offsets[*index];
        }
    }
    0.0
}

fn reveal_top(top: f32, height: f32, start: f32, end: f32) -> f32 {
    if start < top || end - start > height {
        start
    } else if end > top + height {
        end - height
    } else {
        top
    }
}

fn visible_rows(offsets: &[f32], top: f32, bottom: f32) -> std::ops::Range<usize> {
    let count = offsets.len() - 1;
    let first = offsets
        .partition_point(|offset| *offset <= top)
        .saturating_sub(1);
    let last = offsets.partition_point(|offset| *offset < bottom);
    first.saturating_sub(2).min(count)..last.saturating_add(2).min(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offsets(heights: &[f32]) -> Vec<f32> {
        offsets_with_gap(heights, 0.0, 0.0)
    }

    #[test]
    fn mixed_rows_reveal_their_full_extent() {
        let offsets = offsets(&[20.0, 40.0, 20.0, 40.0]);
        assert_eq!(reveal_top(0.0, 50.0, offsets[2], offsets[3]), 30.0);
        assert_eq!(reveal_top(70.0, 50.0, offsets[1], offsets[2]), 20.0);
        assert_eq!(reveal_top(20.0, 50.0, offsets[1], offsets[2]), 20.0);
    }

    #[test]
    fn insertion_keeps_the_same_row_at_the_viewport_top() {
        let keys: Vec<_> = (0..3).map(egui::Id::new).collect();
        let memory = ListMemory {
            keys: keys.clone(),
            offsets: offsets(&[20.0, 40.0, 20.0]),
            top: 25.0,
            ..Default::default()
        };
        let changed = vec![egui::Id::new(9), keys[0], keys[1], keys[2]];
        assert_eq!(
            anchored_top(&memory, &changed, &offsets(&[30.0, 20.0, 40.0, 20.0])),
            55.0
        );
        assert_eq!(
            anchored_top(&memory, &[keys[0], keys[2]], &offsets(&[20.0, 20.0])),
            0.0
        );
    }

    #[test]
    fn construction_range_is_bounded_by_the_viewport() {
        let offsets = offsets(&vec![20.0; 10_000]);
        assert_eq!(visible_rows(&offsets, 100_000.0, 100_300.0), 4998..5017);
        assert_eq!(visible_rows(&[0.0], 0.0, 300.0), 0..0);
        assert_eq!(visible_rows(&[0.0, 20.0], 100_000.0, 100_300.0), 0..1);
    }

    #[test]
    fn small_virtual_viewport_preserves_allocated_height() {
        let context = egui::Context::default();
        context.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        let mut gui = Dgui::new();
        let built = std::cell::Cell::new(0_usize);
        let row_two_top = std::cell::Cell::new(None::<f32>);
        context
            .run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(200.0, 200.0),
                    )),
                    ..Default::default()
                },
                |host| {
                    gui.show_styled(host, Style::column().width(40.0).height(30.0), |ui| {
                        ui.add(
                            VirtualList::uniform(
                                20,
                                20.0,
                                |index| index,
                                |ui, index| {
                                    built.set(built.get() + 1);
                                    let row_two_top = &row_two_top;
                                    ui.add(Frame::new().height(20.0).shrink(0.0).on_response(
                                        move |response| {
                                            if index == 2 {
                                                row_two_top.set(Some(response.rect.top()));
                                            }
                                        },
                                    ));
                                },
                            )
                            .reveal(2_usize)
                            .frame(),
                        );
                    });
                },
            )
            .drop_without_applying_deltas();
        assert_eq!(built.get(), 5);
        assert_eq!(row_two_top.get(), Some(10.0));
    }

    #[test]
    fn dynamic_list_measures_variable_rows_bounds_construction_and_follows_end() {
        let context = egui::Context::default();
        context.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        let mut gui = Dgui::new();
        let real_heights: Vec<f32> = (0..500)
            .map(|i| match i % 3 {
                0 => 24.0,
                1 => 72.0,
                _ => 48.0,
            })
            .collect();
        let built = std::cell::Cell::new(0_usize);
        let last_row_bottom = std::cell::Cell::new(None::<f32>);

        for _ in 0..3 {
            built.set(0);
            last_row_bottom.set(None);
            context
                .run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(300.0, 300.0),
                        )),
                        ..Default::default()
                    },
                    |host| {
                        gui.show_styled(host, Style::column().width(240.0).height(160.0), |ui| {
                            ui.add(
                                VirtualList::dynamic(
                                    real_heights.len(),
                                    40.0,
                                    |index| index,
                                    |ui, index| {
                                        built.set(built.get() + 1);
                                        let h = real_heights[index];
                                        let last_row_bottom = &last_row_bottom;
                                        let is_last = index + 1 == real_heights.len();
                                        ui.add(Frame::new().height(h).shrink(0.0).on_response(
                                            move |response| {
                                                if is_last {
                                                    last_row_bottom
                                                        .set(Some(response.rect.bottom()));
                                                }
                                            },
                                        ));
                                    },
                                )
                                .gap(6.0)
                                .follow_end(true)
                                .frame(),
                            );
                        });
                    },
                )
                .drop_without_applying_deltas();
        }

        // Only rows intersecting the 160pt viewport + overscan are constructed.
        assert!(built.get() < 15, "built {} rows out of 500", built.get());
        // The last row settles cleanly at the bottom of the 160pt viewport.
        let bottom = last_row_bottom.get().expect("last row rendered");
        assert!(
            (bottom - 160.0).abs() <= 1.5,
            "expected last row near viewport bottom 160.0, got {bottom}"
        );
    }

    #[test]
    fn dynamic_auto_height_sizes_to_measured_content_and_clamps_to_max_height() {
        let context = egui::Context::default();
        context.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        let mut gui = Dgui::new();
        let row_heights = [30.0_f32, 50.0, 40.0];

        // Short list settles to exact measured content height (30 + 50 + 40 + 2*8 = 136).
        for _ in 0..2 {
            context
                .run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(300.0, 400.0),
                        )),
                        ..Default::default()
                    },
                    |host| {
                        gui.show_styled(host, Style::column().width(240.0).max_height(300.0), |ui| {
                            ui.add(
                                VirtualList::dynamic(
                                    row_heights.len(),
                                    60.0,
                                    |index| index,
                                    |ui, index| {
                                        ui.add(Frame::new().height(row_heights[index]).shrink(0.0));
                                    },
                                )
                                .gap(8.0)
                                .auto_height(true)
                                .frame(),
                            );
                        });
                    },
                )
                .drop_without_applying_deltas();
        }
        assert_eq!(gui.last_layout[0].1.height(), 136.0);
        assert_eq!(gui.last_layout[1].1.height(), 136.0);

        // Tall list clamps to max_height (200.0) without overflowing.
        let mut tall_gui = Dgui::new();
        for _ in 0..2 {
            context
                .run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(300.0, 400.0),
                        )),
                        ..Default::default()
                    },
                    |host| {
                        tall_gui.show_styled(
                            host,
                            Style::column().width(240.0).max_height(200.0),
                            |ui| {
                                ui.add(Frame::new().height(40.0).shrink(0.0));
                                ui.add(
                                    VirtualList::dynamic(
                                        20,
                                        50.0,
                                        |index| index,
                                        |ui, _| {
                                            ui.add(Frame::new().height(50.0).shrink(0.0));
                                        },
                                    )
                                    .gap(8.0)
                                    .auto_height(true)
                                    .frame(),
                                );
                            },
                        );
                    },
                )
                .drop_without_applying_deltas();
        }
        assert_eq!(tall_gui.last_layout[0].1.height(), 200.0);
        assert_eq!(tall_gui.last_layout[2].1.height(), 160.0);
    }
}
