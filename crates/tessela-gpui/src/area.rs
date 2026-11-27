//! The text of a `TextArea` as drawn: its lines of text, each wrapped into
//! rows at the width of the field, and the way between offsets and pixels
//! (docs/adr/0026). Everything here is relative to the top left of the text,
//! before scrolling; [`crate::field`] puts it on the screen.

use gpui::{
    App, Bounds, Pixels, Point, SharedString, TextAlign, TextRun, Window, WrappedLine, point, px,
    size,
};

/// A line of text and the rows it wrapped into.
struct Line {
    /// Where it starts in the text.
    start: usize,
    top: Pixels,
    /// Where each row starts, in the line. The first is 0.
    rows: Vec<usize>,
    wrapped: WrappedLine,
}

pub(crate) struct AreaLayout {
    lines: Vec<Line>,
    line_height: Pixels,
    len: usize,
}

impl AreaLayout {
    /// `text` shaped with `runs`, wrapped at `width`. The runs cover the line
    /// breaks too.
    pub fn shape(
        text: &str,
        runs: &[TextRun],
        font_size: Pixels,
        width: Pixels,
        line_height: Pixels,
        window: &mut Window,
    ) -> Self {
        let shaped = window
            .text_system()
            .shape_text(
                SharedString::from(text.to_string()),
                font_size,
                runs,
                Some(width.max(px(1.))),
                None,
            )
            .unwrap_or_default();
        let mut lines = Vec::with_capacity(shaped.len());
        let (mut start, mut top) = (0, px(0.));
        for wrapped in shaped {
            let rows = std::iter::once(0)
                .chain(wrapped.wrap_boundaries().iter().map(|b| {
                    let run = &wrapped.runs()[b.run_ix];
                    run.glyphs[b.glyph_ix].index
                }))
                .collect::<Vec<_>>();
            let height = line_height * rows.len() as f32;
            let len = wrapped.len();
            lines.push(Line {
                start,
                top,
                rows,
                wrapped,
            });
            start += len + 1;
            top += height;
        }
        Self {
            lines,
            line_height,
            len: text.len(),
        }
    }

    pub fn line_height(&self) -> Pixels {
        self.line_height
    }

    /// The height of all the rows.
    pub fn height(&self) -> Pixels {
        self.lines.last().map_or(self.line_height, |l| {
            l.top + self.line_height * l.rows.len() as f32
        })
    }

    /// The line `at` is on.
    fn line_of(&self, at: usize) -> Option<&Line> {
        let i = self.lines.partition_point(|l| l.start <= at);
        self.lines.get(i.checked_sub(1)?)
    }

    /// The top left of the row `at` is on, and its x there. An offset where a
    /// row wraps is the start of the next row.
    pub fn position(&self, at: usize) -> Point<Pixels> {
        let Some(line) = self.line_of(at.min(self.len)) else {
            return point(px(0.), px(0.));
        };
        let local = (at - line.start).min(line.wrapped.len());
        let row = line.rows.partition_point(|&s| s <= local) - 1;
        let x = if local == line.rows[row] {
            px(0.)
        } else {
            self.x_end(line, local)
        };
        point(x, line.top + self.line_height * row as f32)
    }

    /// The x of `local` as the end of the row it closes: where a row wraps,
    /// the end of the row before.
    fn x_end(&self, line: &Line, local: usize) -> Pixels {
        line.wrapped
            .position_for_index(local, self.line_height)
            .map_or(px(0.), |p| p.x)
    }

    /// The offset closest to `p`. Above the text is its start; below, its end.
    /// Past the end of a row that wraps is before its last character, so that
    /// the caret stays on the row clicked.
    pub fn index_at(&self, p: Point<Pixels>) -> usize {
        if p.y < px(0.) {
            return 0;
        }
        let i = self.lines.partition_point(|l| l.top <= p.y);
        let Some(line) = i.checked_sub(1).and_then(|i| self.lines.get(i)) else {
            return 0;
        };
        let rows = line.rows.len();
        let row = (((p.y - line.top) / self.line_height) as usize).min(rows - 1);
        if row == rows - 1 && p.y >= line.top + self.line_height * rows as f32 {
            // Below the last row of the last line.
            if i == self.lines.len() {
                return self.len;
            }
        }
        let y = self.line_height * row as f32 + self.line_height / 2.;
        let local = match line
            .wrapped
            .closest_index_for_position(point(p.x.max(px(0.)), y), self.line_height)
        {
            Ok(i) | Err(i) => i,
        };
        let local = match line.rows.get(row + 1) {
            Some(&next) if local >= next => line.wrapped.text[..next]
                .char_indices()
                .next_back()
                .map_or(next, |(i, _)| i.max(line.rows[row])),
            _ => local,
        };
        line.start + local
    }

    /// The rectangles that show `range` selected, a row each. A selection
    /// that takes the break at the end of a line shows a little past it.
    pub fn rects(&self, range: std::ops::Range<usize>) -> Vec<Bounds<Pixels>> {
        let mut out = Vec::new();
        let lh = self.line_height;
        for line in &self.lines {
            let len = line.wrapped.len();
            let end = line.start + len;
            if end < range.start || line.start > range.end {
                continue;
            }
            for (k, &row) in line.rows.iter().enumerate() {
                let row_end = line.rows.get(k + 1).copied().unwrap_or(len);
                let a = range.start.saturating_sub(line.start).max(row);
                let b = (range.end - line.start.min(range.end)).min(row_end);
                let past_break = k == line.rows.len() - 1 && range.end > end;
                if a > b || (a == b && !past_break) {
                    continue;
                }
                let x0 = if a == row { px(0.) } else { self.x_end(line, a) };
                let mut x1 = if b == row { px(0.) } else { self.x_end(line, b) };
                if past_break {
                    x1 += lh / 3.;
                }
                let top = line.top + lh * k as f32;
                out.push(Bounds::from_corners(point(x0, top), point(x1, top + lh)));
            }
        }
        out
    }

    /// Paints the lines that fall in `view`, with the text's top left at
    /// `origin`.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        view: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        for line in &self.lines {
            let top = origin.y + line.top;
            let bottom = top + self.line_height * line.rows.len() as f32;
            if bottom < view.top() || top > view.bottom() {
                continue;
            }
            let at = point(origin.x, top);
            if let Err(e) = line
                .wrapped
                .paint(at, self.line_height, TextAlign::Left, None, window, cx)
            {
                log::warn!("text area: paint: {e}");
            }
        }
    }

    /// The caret's rectangle at `at`, `width` wide.
    pub fn caret(&self, at: usize, width: Pixels) -> Bounds<Pixels> {
        Bounds::new(self.position(at), size(width, self.line_height))
    }
}
