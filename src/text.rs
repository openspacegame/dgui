//! Text measurement and drawing share whitespace and line-breaking policies.
use crate::{AvailableSpace, Frame, MeasureInput, Overflow, Typography};
use ahash::AHashMap;
use egui::{Color32, FontFamily, FontId, FontSelection, TextStyle};
use std::{
    hash::{Hash, Hasher},
    sync::{Arc, Mutex},
};
use unicode_segmentation::UnicodeSegmentation;

/// Whitespace preservation and wrapping, following the named CSS modes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WhiteSpace {
    /// Collapse spaces and newlines, and wrap at normal line breaks.
    #[default]
    Normal,
    /// Collapse spaces and newlines without wrapping.
    NoWrap,
    /// Preserve spaces and newlines without wrapping.
    Pre,
    /// Preserve spaces and newlines, allowing wrapping.
    PreWrap,
    /// Preserve newlines, collapse spaces, and allow wrapping.
    PreLine,
}

/// Additional break opportunities for otherwise unbreakable text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverflowWrap {
    /// Use Unicode line-break opportunities; long words may overflow.
    #[default]
    Normal,
    /// Allow breaks between grapheme clusters, including for intrinsic sizing.
    Anywhere,
}

/// How a clipped single line indicates omitted text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextOverflow {
    /// Clip without an indicator.
    #[default]
    Clip,
    /// Replace the end of an overflowing single line with an ellipsis.
    Ellipsis,
}

/// Horizontal placement of text within its allocated content width.
/// dgui currently supports horizontal, left-to-right layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextAlign {
    /// Align to the left edge.
    #[default]
    Start,
    /// Center each line.
    Center,
    /// Align to the right edge.
    End,
}

/// One styled run inside a multi-span [`Text`] leaf.
///
/// Unset typography and color fields inherit from the enclosing [`Text`] leaf.
#[derive(Clone, Debug)]
pub struct TextSpan {
    text: String,
    font: Option<FontSelection>,
    family: Option<FontFamily>,
    color: Option<Color32>,
    background: Option<Color32>,
    italics: bool,
    underline: bool,
    strikethrough: bool,
}

impl TextSpan {
    /// Create a span inheriting font, family, and color from its parent [`Text`].
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            font: None,
            family: None,
            color: None,
            background: None,
            italics: false,
            underline: false,
            strikethrough: false,
        }
    }

    /// Override the semantic text style or explicit font for this span.
    pub fn font(mut self, font: impl Into<FontSelection>) -> Self {
        self.font = Some(font.into());
        self
    }

    /// Override the font family while preserving the resolved font size.
    pub fn font_family(mut self, family: FontFamily) -> Self {
        self.family = Some(family);
        self
    }

    /// Override the foreground text color for this span.
    pub fn color(mut self, color: Color32) -> Self {
        self.color = Some(color);
        self
    }

    /// Highlight this span behind its glyphs, such as for inline code.
    pub fn background(mut self, color: Color32) -> Self {
        self.background = Some(color);
        self
    }

    /// Render this span with oblique italic styling.
    pub fn italics(mut self, italics: bool) -> Self {
        self.italics = italics;
        self
    }

    /// Draw a baseline underline using the resolved foreground color.
    pub fn underline(mut self, underline: bool) -> Self {
        self.underline = underline;
        self
    }

    /// Draw a strikethrough line using the resolved foreground color.
    pub fn strikethrough(mut self, strikethrough: bool) -> Self {
        self.strikethrough = strikethrough;
        self
    }
}

impl PartialEq for TextSpan {
    fn eq(&self, other: &Self) -> bool {
        let same_font = match (&self.font, &other.font) {
            (None, None) => true,
            (Some(a), Some(b)) => same_font_selection(a, b),
            _ => false,
        };
        same_font
            && self.text == other.text
            && self.family == other.family
            && self.color == other.color
            && self.background == other.background
            && self.italics == other.italics
            && self.underline == other.underline
            && self.strikethrough == other.strikethrough
    }
}

/// A text leaf whose measurement and painting use the same policies.
///
/// Typography is explicit, not inherited from parent frames. Semantic egui
/// text styles are resolved against the current theme on each layout pass.
/// Convert with [`frame`](Self::frame) to apply ordinary frame layout and events.
#[derive(Clone)]
pub struct Text {
    value: String,
    spans: Option<Vec<TextSpan>>,
    width_samples: Option<std::sync::Arc<[String]>>,
    font: FontSelection,
    family: Option<FontFamily>,
    color: Option<Color32>,
    whitespace: WhiteSpace,
    wrapping: OverflowWrap,
    overflow: TextOverflow,
    align: TextAlign,
}

impl Text {
    /// Body text with normal whitespace and wrapping.
    pub fn new(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            spans: None,
            width_samples: None,
            font: FontSelection::Style(TextStyle::Body),
            family: None,
            color: None,
            whitespace: WhiteSpace::Normal,
            wrapping: OverflowWrap::Normal,
            overflow: TextOverflow::Clip,
            align: TextAlign::Start,
        }
    }

    /// Multi-span rich text sharing one whitespace, wrapping, and alignment policy.
    ///
    /// Span style fields left unset inherit from this [`Text`] leaf.
    pub fn spans(spans: impl IntoIterator<Item = TextSpan>) -> Self {
        let spans: Vec<TextSpan> = spans.into_iter().collect();
        let value: String = spans.iter().map(|span| span.text.as_str()).collect();
        Self {
            value,
            spans: Some(spans),
            width_samples: None,
            font: FontSelection::Style(TextStyle::Body),
            family: None,
            color: None,
            whitespace: WhiteSpace::Normal,
            wrapping: OverflowWrap::Normal,
            overflow: TextOverflow::Clip,
            align: TextAlign::Start,
        }
    }

    /// Size this text column to the widest sample using this leaf's font.
    /// Share the samples between rows to align a column without application
    /// text measurement. Explicit layout widths still take precedence.
    pub fn width_samples(mut self, samples: std::sync::Arc<[String]>) -> Self {
        self.width_samples = Some(samples);
        self
    }

    /// Select a semantic text style or an explicit font.
    pub fn font(mut self, font: impl Into<FontSelection>) -> Self {
        self.font = font.into();
        self
    }

    /// Override the family while preserving the semantic style's size.
    pub fn font_family(mut self, family: FontFamily) -> Self {
        self.family = Some(family);
        self
    }

    /// Set the text color. The theme's text color is used by default.
    pub fn color(mut self, color: Color32) -> Self {
        self.color = Some(color);
        self
    }

    /// Choose whitespace preservation and whether lines may wrap.
    pub fn white_space(mut self, value: WhiteSpace) -> Self {
        self.whitespace = value;
        self
    }

    /// Choose normal or additional grapheme break opportunities.
    pub fn overflow_wrap(mut self, value: OverflowWrap) -> Self {
        self.wrapping = value;
        self
    }

    /// Choose the overflow indicator. Ellipsis applies to a non-wrapping,
    /// horizontally clipped frame; it does not change intrinsic measurements.
    pub fn text_overflow(mut self, value: TextOverflow) -> Self {
        self.overflow = value;
        self
    }

    /// Align each line within the allocated width.
    pub fn text_align(mut self, value: TextAlign) -> Self {
        self.align = value;
        self
    }

    /// Compose this leaf using the ordinary frame layout and event API.
    pub fn frame<'a>(self) -> Frame<'a> {
        Frame {
            content: crate::Content::Text(self),
            ..Frame::new()
        }
    }

    fn wraps(&self) -> bool {
        matches!(
            self.whitespace,
            WhiteSpace::Normal | WhiteSpace::PreWrap | WhiteSpace::PreLine
        )
    }

    fn preserves_spaces(&self) -> bool {
        matches!(self.whitespace, WhiteSpace::Pre | WhiteSpace::PreWrap)
    }

    fn normalized(&self) -> String {
        let text = self.value.replace("\r\n", "\n").replace('\r', "\n");
        if self.preserves_spaces() {
            return text;
        }
        let mut result = String::with_capacity(text.len());
        let mut space = false;
        for ch in text.chars() {
            if ch == '\n' && self.whitespace == WhiteSpace::PreLine {
                result.push('\n');
                space = false;
            } else if matches!(ch, ' ' | '\t' | '\n' | '\u{000c}') {
                space = true;
            } else {
                if space && !result.is_empty() && !result.ends_with('\n') {
                    result.push(' ');
                }
                result.push(ch);
                space = false;
            }
        }
        result
    }

    fn font_id(&self, ctx: &egui::Context) -> FontId {
        let mut font = self.font.clone().resolve(&ctx.global_style());
        if let Some(family) = &self.family {
            font.family = family.clone();
        }
        font
    }

    fn tint(&self, ctx: &egui::Context) -> Color32 {
        self.color
            .unwrap_or_else(|| ctx.global_style().visuals.text_color())
    }

    fn unwrapped(&self, ctx: &egui::Context, text: &str) -> Arc<egui::Galley> {
        let font = self.font_id(ctx);
        let color = self.tint(ctx);
        ctx.fonts_mut(|fonts| fonts.layout_no_wrap(text.to_owned(), font, color))
    }

    fn pieces<'a>(&self, paragraph: &'a str) -> Vec<&'a str> {
        let mut start = 0;
        unicode_linebreak::linebreaks(paragraph)
            .map(|(end, _)| {
                let piece = &paragraph[start..end];
                start = end;
                piece
            })
            .collect()
    }

    fn line_end<'a>(&self, line: &'a str) -> &'a str {
        if self.preserves_spaces() {
            line
        } else {
            line.trim_end_matches([' ', '\t'])
        }
    }

    fn min_width(&self, ctx: &egui::Context, normalized: &str) -> f32 {
        normalized
            .split('\n')
            .map(|paragraph| {
                if !self.wraps() {
                    return self.unwrapped(ctx, paragraph).size().x;
                }
                let pieces = if self.wrapping == OverflowWrap::Anywhere {
                    paragraph.graphemes(true).collect()
                } else {
                    self.pieces(paragraph)
                };
                pieces
                    .into_iter()
                    .map(|piece| self.unwrapped(ctx, self.line_end(piece)).size().x)
                    .fold(0.0, f32::max)
            })
            .fold(0.0, f32::max)
    }

    fn wrapped(&self, ctx: &egui::Context, text: &str, width: f32) -> String {
        if !self.wraps() || !width.is_finite() || self.unwrapped(ctx, text).size().x <= width {
            return text.to_owned();
        }
        const KERNING_MARGIN: f32 = 4.0;
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            let mut line = String::new();
            let mut line_width = 0.0_f32;
            for piece in self.pieces(paragraph) {
                let piece_width = self.unwrapped(ctx, piece).size().x;
                if !line.is_empty() {
                    if line_width + piece_width > width - KERNING_MARGIN {
                        let candidate = format!("{line}{piece}");
                        let exact = self.unwrapped(ctx, self.line_end(&candidate)).size().x;
                        if exact > width {
                            lines.push(self.line_end(&line).to_owned());
                            line.clear();
                            line_width = 0.0;
                        } else {
                            line_width = exact;
                        }
                    } else {
                        line_width += piece_width;
                    }
                }
                let (piece, piece_trimmed_width) = if line.is_empty() && !self.preserves_spaces() {
                    let trimmed = piece.trim_start_matches([' ', '\t']);
                    let w = if trimmed.len() == piece.len() {
                        piece_width
                    } else {
                        self.unwrapped(ctx, trimmed).size().x
                    };
                    (trimmed, w)
                } else {
                    (piece, piece_width)
                };
                if self.wrapping == OverflowWrap::Anywhere
                    && piece_trimmed_width > width - KERNING_MARGIN
                    && self.unwrapped(ctx, self.line_end(piece)).size().x > width
                {
                    for grapheme in piece.graphemes(true) {
                        let candidate = format!("{line}{grapheme}");
                        if !line.is_empty()
                            && self.unwrapped(ctx, self.line_end(&candidate)).size().x > width
                        {
                            lines.push(self.line_end(&line).to_owned());
                            line.clear();
                        }
                        line.push_str(grapheme);
                    }
                    line_width = self.unwrapped(ctx, &line).size().x;
                } else {
                    if line.is_empty() {
                        line_width = piece_trimmed_width;
                    }
                    line.push_str(piece);
                }
            }
            lines.push(self.line_end(&line).to_owned());
        }
        lines.join("\n")
    }

    fn halign(&self) -> egui::Align {
        match self.align {
            TextAlign::Start => egui::Align::Min,
            TextAlign::Center => egui::Align::Center,
            TextAlign::End => egui::Align::Max,
        }
    }

    fn base_format(&self, ctx: &egui::Context) -> egui::text::TextFormat {
        egui::text::TextFormat {
            font_id: self.font_id(ctx),
            color: self.tint(ctx),
            ..Default::default()
        }
    }

    fn span_formats(&self, ctx: &egui::Context, spans: &[TextSpan]) -> Vec<egui::text::TextFormat> {
        let style = ctx.global_style();
        let default_color = self.color.unwrap_or_else(|| style.visuals.text_color());
        spans
            .iter()
            .map(|span| {
                let mut font_id = span
                    .font
                    .as_ref()
                    .unwrap_or(&self.font)
                    .clone()
                    .resolve(&style);
                if let Some(family) = span.family.as_ref().or(self.family.as_ref()) {
                    font_id.family = family.clone();
                }
                let color = span.color.unwrap_or(default_color);
                egui::text::TextFormat {
                    font_id,
                    color,
                    background: span.background.unwrap_or(Color32::TRANSPARENT),
                    italics: span.italics,
                    underline: if span.underline {
                        egui::Stroke::new(1.0, color)
                    } else {
                        egui::Stroke::NONE
                    },
                    strikethrough: if span.strikethrough {
                        egui::Stroke::new(1.0, color)
                    } else {
                        egui::Stroke::NONE
                    },
                    ..Default::default()
                }
            })
            .collect()
    }

    fn normalize_spans(&self, spans: &[TextSpan]) -> NormalizedSpans {
        let mut plain = String::with_capacity(self.value.len());
        let mut runs: Vec<(usize, std::ops::Range<usize>)> = Vec::with_capacity(spans.len());
        let preserves = self.preserves_spaces();
        let pre_line = self.whitespace == WhiteSpace::PreLine;
        let mut pending_space: Option<usize> = None;

        let push_char = |plain: &mut String,
                         runs: &mut Vec<(usize, std::ops::Range<usize>)>,
                         span_index: usize,
                         ch: char| {
            let start = plain.len();
            plain.push(ch);
            let end = plain.len();
            if let Some((last_span, last_range)) = runs.last_mut()
                && *last_span == span_index
                && last_range.end == start
            {
                last_range.end = end;
            } else {
                runs.push((span_index, start..end));
            }
        };

        for (span_index, span) in spans.iter().enumerate() {
            let text = span.text.replace("\r\n", "\n").replace('\r', "\n");
            if preserves {
                if !text.is_empty() {
                    let start = plain.len();
                    plain.push_str(&text);
                    runs.push((span_index, start..plain.len()));
                }
                continue;
            }
            for ch in text.chars() {
                if ch == '\n' && pre_line {
                    push_char(&mut plain, &mut runs, span_index, '\n');
                    pending_space = None;
                } else if matches!(ch, ' ' | '\t' | '\n' | '\u{000c}') {
                    if pending_space.is_none() {
                        pending_space = Some(span_index);
                    }
                } else {
                    if let Some(space_span) = pending_space.take()
                        && !plain.is_empty()
                        && !plain.ends_with('\n')
                    {
                        push_char(&mut plain, &mut runs, space_span, ' ');
                    }
                    push_char(&mut plain, &mut runs, span_index, ch);
                }
            }
        }

        NormalizedSpans { plain, runs }
    }

    fn trim_range_end(
        &self,
        plain: &str,
        range: std::ops::Range<usize>,
    ) -> std::ops::Range<usize> {
        if self.preserves_spaces() {
            return range;
        }
        let trimmed = plain[range.clone()].trim_end_matches([' ', '\t']);
        range.start..(range.start + trimmed.len())
    }

    fn trim_range_start(
        &self,
        plain: &str,
        range: std::ops::Range<usize>,
    ) -> std::ops::Range<usize> {
        if self.preserves_spaces() {
            return range;
        }
        let slice = &plain[range.clone()];
        let trimmed = slice.trim_start_matches([' ', '\t']);
        let offset = slice.len() - trimmed.len();
        (range.start + offset)..range.end
    }

    fn spans_job(
        &self,
        norm: &NormalizedSpans,
        formats: &[egui::text::TextFormat],
        base: &egui::text::TextFormat,
        lines: &[std::ops::Range<usize>],
        halign: egui::Align,
        wrap_width: f32,
    ) -> egui::text::LayoutJob {
        let mut job = egui::text::LayoutJob {
            halign,
            ..Default::default()
        };
        job.wrap.max_width = wrap_width;
        let mut appended = false;
        for (line_idx, line) in lines.iter().enumerate() {
            if line_idx > 0 {
                job.append("\n", 0.0, base.clone());
                appended = true;
            }
            for (span_index, run_range) in &norm.runs {
                if run_range.end <= line.start {
                    continue;
                }
                if run_range.start >= line.end {
                    break;
                }
                let start = run_range.start.max(line.start);
                let end = run_range.end.min(line.end);
                if start < end {
                    job.append(&norm.plain[start..end], 0.0, formats[*span_index].clone());
                    appended = true;
                }
            }
        }
        if !appended {
            job.append("", 0.0, base.clone());
        }
        job
    }

    fn measure_span_range(
        &self,
        ctx: &egui::Context,
        norm: &NormalizedSpans,
        formats: &[egui::text::TextFormat],
        base: &egui::text::TextFormat,
        range: std::ops::Range<usize>,
    ) -> f32 {
        if range.is_empty() {
            return 0.0;
        }
        let job = self.spans_job(
            norm,
            formats,
            base,
            &[range],
            egui::Align::Min,
            f32::INFINITY,
        );
        ctx.fonts_mut(|fonts| fonts.layout_job(job)).size().x
    }

    fn min_width_spans(
        &self,
        ctx: &egui::Context,
        norm: &NormalizedSpans,
        formats: &[egui::text::TextFormat],
        base: &egui::text::TextFormat,
    ) -> f32 {
        let mut max_width = 0.0_f32;
        for para in paragraph_ranges(&norm.plain) {
            if !self.wraps() {
                max_width = max_width.max(self.measure_span_range(ctx, norm, formats, base, para));
                continue;
            }
            let slice = &norm.plain[para.clone()];
            if self.wrapping == OverflowWrap::Anywhere {
                for (offset, grapheme) in slice.grapheme_indices(true) {
                    let range = self.trim_range_end(
                        &norm.plain,
                        (para.start + offset)..(para.start + offset + grapheme.len()),
                    );
                    max_width =
                        max_width.max(self.measure_span_range(ctx, norm, formats, base, range));
                }
            } else {
                let mut start = 0;
                for (end, _) in unicode_linebreak::linebreaks(slice) {
                    let range = self
                        .trim_range_end(&norm.plain, (para.start + start)..(para.start + end));
                    max_width =
                        max_width.max(self.measure_span_range(ctx, norm, formats, base, range));
                    start = end;
                }
            }
        }
        max_width
    }

    fn wrapped_span_lines(
        &self,
        ctx: &egui::Context,
        norm: &NormalizedSpans,
        formats: &[egui::text::TextFormat],
        base: &egui::text::TextFormat,
        width: f32,
    ) -> Vec<std::ops::Range<usize>> {
        let paragraphs = paragraph_ranges(&norm.plain);
        if !self.wraps() || !width.is_finite() {
            return paragraphs;
        }
        let full_job = self.spans_job(
            norm,
            formats,
            base,
            &paragraphs,
            egui::Align::Min,
            f32::INFINITY,
        );
        if ctx.fonts_mut(|fonts| fonts.layout_job(full_job)).size().x <= width {
            return paragraphs;
        }
        const KERNING_MARGIN: f32 = 4.0;
        let mut lines = Vec::new();
        for para in paragraphs {
            let mut line: Option<std::ops::Range<usize>> = None;
            let mut line_width = 0.0_f32;
            let para_slice = &norm.plain[para.clone()];
            let mut piece_start = 0;
            for (piece_end, _) in unicode_linebreak::linebreaks(para_slice) {
                let abs_piece = (para.start + piece_start)..(para.start + piece_end);
                piece_start = piece_end;
                let piece_width =
                    self.measure_span_range(ctx, norm, formats, base, abs_piece.clone());
                if let Some(current) = &line {
                    if line_width + piece_width > width - KERNING_MARGIN {
                        let candidate =
                            self.trim_range_end(&norm.plain, current.start..abs_piece.end);
                        let exact = self.measure_span_range(ctx, norm, formats, base, candidate);
                        if exact > width {
                            lines.push(self.trim_range_end(&norm.plain, current.clone()));
                            line = None;
                            line_width = 0.0;
                        } else {
                            line_width = exact;
                        }
                    } else {
                        line_width += piece_width;
                    }
                }
                let (piece, piece_trimmed_width) = if line.is_none() {
                    let trimmed = self.trim_range_start(&norm.plain, abs_piece.clone());
                    let w = if trimmed == abs_piece {
                        piece_width
                    } else {
                        self.measure_span_range(ctx, norm, formats, base, trimmed.clone())
                    };
                    (trimmed, w)
                } else {
                    (abs_piece, piece_width)
                };
                if self.wrapping == OverflowWrap::Anywhere
                    && piece_trimmed_width > width - KERNING_MARGIN
                    && self.measure_span_range(
                        ctx,
                        norm,
                        formats,
                        base,
                        self.trim_range_end(&norm.plain, piece.clone()),
                    ) > width
                {
                    for (offset, grapheme) in norm.plain[piece.clone()].grapheme_indices(true) {
                        let g_start = piece.start + offset;
                        let g_end = g_start + grapheme.len();
                        if let Some(current) = &line {
                            let candidate =
                                self.trim_range_end(&norm.plain, current.start..g_end);
                            if self.measure_span_range(ctx, norm, formats, base, candidate) > width
                            {
                                lines.push(self.trim_range_end(&norm.plain, current.clone()));
                                line = None;
                            }
                        }
                        line = Some(match line {
                            Some(current) => current.start..g_end,
                            None => g_start..g_end,
                        });
                    }
                    line_width = line.as_ref().map_or(0.0, |current| {
                        self.measure_span_range(ctx, norm, formats, base, current.clone())
                    });
                } else if !piece.is_empty() || line.is_some() {
                    if line.is_none() {
                        line_width = piece_trimmed_width;
                    }
                    line = Some(match line {
                        Some(current) => current.start..piece.end,
                        None => piece,
                    });
                }
            }
            lines.push(
                line.map(|current| self.trim_range_end(&norm.plain, current))
                    .unwrap_or(para.start..para.start),
            );
        }
        lines
    }

    fn compute_galley(&self, ctx: &egui::Context, width: f32, elide: bool) -> Arc<egui::Galley> {
        if let Some(spans) = &self.spans {
            let norm = self.normalize_spans(spans);
            let formats = self.span_formats(ctx, spans);
            let base = self.base_format(ctx);
            let mut job = if elide {
                let paragraphs = paragraph_ranges(&norm.plain);
                let mut job = self.spans_job(
                    &norm,
                    &formats,
                    &base,
                    &paragraphs,
                    self.halign(),
                    width,
                );
                job.wrap.max_rows = 1;
                job.wrap.break_anywhere = true;
                job
            } else {
                let lines = self.wrapped_span_lines(ctx, &norm, &formats, &base, width);
                self.spans_job(
                    &norm,
                    &formats,
                    &base,
                    &lines,
                    self.halign(),
                    f32::INFINITY,
                )
            };
            job.halign = self.halign();
            ctx.fonts_mut(|fonts| fonts.layout_job(job))
        } else {
            let text = self.normalized();
            if elide {
                let mut job = egui::text::LayoutJob::simple(
                    text,
                    self.font_id(ctx),
                    self.tint(ctx),
                    width,
                );
                job.halign = self.halign();
                job.wrap.max_rows = 1;
                job.wrap.break_anywhere = true;
                ctx.fonts_mut(|fonts| fonts.layout_job(job))
            } else {
                let wrapped = self.wrapped(ctx, &text, width);
                let mut job = egui::text::LayoutJob::simple(
                    wrapped,
                    self.font_id(ctx),
                    self.tint(ctx),
                    f32::INFINITY,
                );
                job.halign = self.halign();
                ctx.fonts_mut(|fonts| fonts.layout_job(job))
            }
        }
    }

    fn layout_galley(&self, ctx: &egui::Context, width: f32, elide: bool) -> Arc<egui::Galley> {
        let width_bits = width.to_bits();
        let hash = self.cache_hash(width_bits, elide);
        let cache = galley_cache(ctx);
        {
            let mut guard = cache.lock().unwrap();
            if !guard.typography.matches(ctx) {
                guard.reset(ctx);
            } else if let Some(entry) = guard.galleys.get(&hash)
                && entry.width_bits == width_bits
                && entry.elide == elide
                && entry.text == *self
            {
                return Arc::clone(&entry.galley);
            }
        }
        let galley = self.compute_galley(ctx, width, elide);
        let mut guard = cache.lock().unwrap();
        if guard.galleys.len() >= MAX_CACHED_GALLEYS {
            guard.galleys.clear();
        }
        guard.galleys.insert(
            hash,
            CachedGalley {
                text: self.clone(),
                width_bits,
                elide,
                galley: Arc::clone(&galley),
            },
        );
        galley
    }

    fn cached_min_width(&self, ctx: &egui::Context) -> f32 {
        let hash = self.cache_hash(0, false);
        let cache = galley_cache(ctx);
        {
            let mut guard = cache.lock().unwrap();
            if !guard.typography.matches(ctx) {
                guard.reset(ctx);
            } else if let Some((cached_text, width)) = guard.min_widths.get(&hash)
                && cached_text == self
            {
                return *width;
            }
        }
        let min_width = if let Some(spans) = &self.spans {
            let norm = self.normalize_spans(spans);
            let formats = self.span_formats(ctx, spans);
            let base = self.base_format(ctx);
            self.min_width_spans(ctx, &norm, &formats, &base)
        } else {
            let text = self.normalized();
            self.min_width(ctx, &text)
        };
        let mut guard = cache.lock().unwrap();
        if guard.min_widths.len() >= MAX_CACHED_GALLEYS {
            guard.min_widths.clear();
        }
        guard.min_widths.insert(hash, (self.clone(), min_width));
        min_width
    }

    fn cache_hash(&self, width_bits: u32, elide: bool) -> u64 {
        let mut hasher = ahash::AHasher::default();
        self.value.hash(&mut hasher);
        hash_font_selection(&self.font, &mut hasher);
        self.family.hash(&mut hasher);
        self.color.hash(&mut hasher);
        (self.whitespace as u8).hash(&mut hasher);
        (self.wrapping as u8).hash(&mut hasher);
        (self.overflow as u8).hash(&mut hasher);
        (self.align as u8).hash(&mut hasher);
        if let Some(spans) = &self.spans {
            spans.len().hash(&mut hasher);
            for span in spans {
                span.text.hash(&mut hasher);
                if let Some(font) = &span.font {
                    1_u8.hash(&mut hasher);
                    hash_font_selection(font, &mut hasher);
                } else {
                    0_u8.hash(&mut hasher);
                }
                span.family.hash(&mut hasher);
                span.color.hash(&mut hasher);
                span.background.hash(&mut hasher);
                span.italics.hash(&mut hasher);
                span.underline.hash(&mut hasher);
                span.strikethrough.hash(&mut hasher);
            }
        }
        width_bits.hash(&mut hasher);
        elide.hash(&mut hasher);
        hasher.finish()
    }

    pub(crate) fn measure(&self, ctx: &egui::Context, input: MeasureInput) -> [f32; 2] {
        let width = input.known[0].unwrap_or_else(|| match input.available[0] {
            AvailableSpace::MinContent => self.cached_min_width(ctx),
            AvailableSpace::MaxContent => f32::INFINITY,
            AvailableSpace::Definite(width) => width,
        });
        let mut size = self.layout_galley(ctx, width.max(0.0), false).size();
        if input.known[0].is_none()
            && let Some(samples) = &self.width_samples
        {
            size.x = samples
                .iter()
                .map(|sample| self.unwrapped(ctx, sample).size().x)
                .fold(size.x, f32::max);
        }
        size.into()
    }

    pub(crate) fn paint(&self, ui: &mut egui::Ui, rect: egui::Rect, overflow: [Overflow; 2]) {
        let ctx = ui.ctx();
        let elide = self.overflow == TextOverflow::Ellipsis
            && !self.wraps()
            && overflow[0] != Overflow::Visible;
        let galley = self.layout_galley(ctx, rect.width().max(0.0), elide);
        let x = match self.align {
            TextAlign::Start => rect.left(),
            TextAlign::Center => rect.center().x,
            TextAlign::End => rect.right(),
        };
        ui.painter()
            .galley(egui::pos2(x, rect.top()), galley, self.tint(ctx));
    }

    pub(crate) fn value(&self) -> &str {
        &self.value
    }
}

const MAX_CACHED_GALLEYS: usize = 1024;

struct CachedGalley {
    text: Text,
    width_bits: u32,
    elide: bool,
    galley: Arc<egui::Galley>,
}

struct GalleyCache {
    typography: Typography,
    galleys: AHashMap<u64, CachedGalley>,
    min_widths: AHashMap<u64, (Text, f32)>,
}

impl GalleyCache {
    fn new(ctx: &egui::Context) -> Self {
        Self {
            typography: Typography::new(ctx),
            galleys: AHashMap::new(),
            min_widths: AHashMap::new(),
        }
    }

    fn reset(&mut self, ctx: &egui::Context) {
        self.typography = Typography::new(ctx);
        self.galleys.clear();
        self.min_widths.clear();
    }
}

fn galley_cache(ctx: &egui::Context) -> Arc<Mutex<GalleyCache>> {
    let id = egui::Id::new("dgui-galley-cache");
    if let Some(existing) = ctx.data(|data| data.get_temp::<Arc<Mutex<GalleyCache>>>(id)) {
        return existing;
    }
    let fresh = Arc::new(Mutex::new(GalleyCache::new(ctx)));
    ctx.data_mut(|data| {
        data.get_temp_mut_or_insert_with(id, || Arc::clone(&fresh))
            .clone()
    })
}

fn hash_font_selection(font: &FontSelection, hasher: &mut impl Hasher) {
    match font {
        FontSelection::Default => 0_u8.hash(hasher),
        FontSelection::FontId(id) => {
            1_u8.hash(hasher);
            id.size.to_bits().hash(hasher);
            id.family.hash(hasher);
        }
        FontSelection::Style(style) => {
            2_u8.hash(hasher);
            style.hash(hasher);
        }
    }
}

struct NormalizedSpans {
    plain: String,
    runs: Vec<(usize, std::ops::Range<usize>)>,
}

fn paragraph_ranges(plain: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (index, byte) in plain.bytes().enumerate() {
        if byte == b'\n' {
            ranges.push(start..index);
            start = index + 1;
        }
    }
    ranges.push(start..plain.len());
    ranges
}

fn same_font_selection(a: &FontSelection, b: &FontSelection) -> bool {
    match (a, b) {
        (FontSelection::Default, FontSelection::Default) => true,
        (FontSelection::FontId(a), FontSelection::FontId(b)) => a == b,
        (FontSelection::Style(a), FontSelection::Style(b)) => a == b,
        _ => false,
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        same_font_selection(&self.font, &other.font)
            && self.value == other.value
            && self.spans == other.spans
            && self.width_samples == other.width_samples
            && self.family == other.family
            && self.color == other.color
            && self.whitespace == other.whitespace
            && self.wrapping == other.wrapping
            && self.overflow == other.overflow
            && self.align == other.align
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_modes_preserve_nonbreaking_spaces_and_authored_lines() {
        let text = Text::new("  one \t two\n three\u{a0}four  ");
        assert_eq!(text.normalized(), "one two three\u{a0}four");
        assert_eq!(
            text.clone().white_space(WhiteSpace::PreLine).normalized(),
            "one two\nthree\u{a0}four"
        );
        assert_eq!(
            text.clone().white_space(WhiteSpace::Pre).normalized(),
            text.value
        );
    }

    #[test]
    fn words_define_intrinsic_minimum_and_anywhere_only_breaks_long_words() {
        let ctx = egui::Context::default();
        ctx.run_ui(Default::default(), |_| {
            let text = Text::new("alpha beta");
            let word = text.unwrapped(&ctx, "alpha").size().x;
            assert_eq!(text.min_width(&ctx, &text.normalized()), word);
            assert_eq!(text.wrapped(&ctx, &text.normalized(), word), "alpha\nbeta");
            assert_eq!(text.wrapped(&ctx, "alpha", word / 2.0), "alpha");
            let anywhere = text.clone().overflow_wrap(OverflowWrap::Anywhere);
            assert!(anywhere.min_width(&ctx, &anywhere.normalized()) < word);
            assert_eq!(
                anywhere.wrapped(&ctx, &anywhere.normalized(), word),
                "alpha\nbeta"
            );
            assert!(anywhere.wrapped(&ctx, "alpha", word / 2.0).contains('\n'));
            let nbsp = Text::new("alpha\u{a0}beta");
            assert_eq!(
                nbsp.min_width(&ctx, &nbsp.normalized()),
                nbsp.unwrapped(&ctx, &nbsp.normalized()).size().x
            );
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn measurement_and_painting_agree_at_fractional_widths_and_zoom() {
        for zoom in [1.0, 1.25, 2.0] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(zoom);
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let measured = std::cell::Cell::new(0.0);
            let output = ctx.run_ui(Default::default(), |ui| {
                let text = Text::new("alpha beta gamma delta");
                measured.set(
                    text.measure(
                        &ctx,
                        MeasureInput {
                            known: [Some(73.25), None],
                            available: [
                                AvailableSpace::Definite(73.25),
                                AvailableSpace::MaxContent,
                            ],
                        },
                    )[1],
                );
                text.paint(
                    ui,
                    egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(73.25, 200.0)),
                    [Overflow::Visible; 2],
                );
            });
            let heights: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.size().y),
                    _ => None,
                })
                .collect();
            assert_eq!(heights, [measured.get()]);
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn spans_normalize_whitespace_without_bleeding_styled_spaces() {
        let text = Text::spans([
            TextSpan::new("  see  "),
            TextSpan::new("code()").background(Color32::DARK_GRAY),
            TextSpan::new("  now  "),
        ]);
        let norm = text.normalize_spans(text.spans.as_ref().unwrap());
        assert_eq!(norm.plain, "see code() now");
        assert_eq!(
            norm.runs
                .iter()
                .map(|(span, range)| (*span, &norm.plain[range.clone()]))
                .collect::<Vec<_>>(),
            vec![(0, "see "), (1, "code()"), (2, " now")]
        );
    }

    #[test]
    fn spans_measurement_and_painting_agree_at_fractional_widths_and_zoom() {
        for zoom in [1.0, 1.25, 2.0] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(zoom);
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let measured = std::cell::Cell::new(0.0);
            let output = ctx.run_ui(Default::default(), |ui| {
                let text = Text::spans([
                    TextSpan::new("Dispatch "),
                    TextSpan::new("Unifleet Freighter 1")
                        .font_family(FontFamily::Monospace)
                        .background(Color32::from_rgb(30, 40, 50)),
                    TextSpan::new(" to "),
                    TextSpan::new("Sol Civic Hub")
                        .italics(true)
                        .underline(true),
                    TextSpan::new("."),
                ])
                .white_space(WhiteSpace::PreLine)
                .overflow_wrap(OverflowWrap::Anywhere);
                measured.set(
                    text.measure(
                        &ctx,
                        MeasureInput {
                            known: [Some(93.5), None],
                            available: [
                                AvailableSpace::Definite(93.5),
                                AvailableSpace::MaxContent,
                            ],
                        },
                    )[1],
                );
                text.paint(
                    ui,
                    egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(93.5, 400.0)),
                    [Overflow::Visible; 2],
                );
            });
            let heights: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.size().y),
                    _ => None,
                })
                .collect();
            assert_eq!(heights, [measured.get()]);
            assert!(measured.get() > 20.0);
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn spans_equality_tracks_text_and_style_changes() {
        let a = Text::spans([TextSpan::new("hi").italics(true)]);
        let b = Text::spans([TextSpan::new("hi").italics(true)]);
        let c = Text::spans([TextSpan::new("hi").strikethrough(true)]);
        assert!(a == b);
        assert!(a != c);
        assert_eq!(a.value(), "hi");
    }
}
