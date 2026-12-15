//! Text: TrueType loading, glyph rasterization and caching, measurement, and
//! line breaking.
//!
//! Glyphs are rasterized on demand by [`fontdue`] into 8-bit coverage masks and
//! cached per font object, so a label costs one rasterization the first frame
//! and a memcpy-shaped blit on every frame after.
//!
//! There is no embedded default typeface. Instead the engine locates one from
//! the host OS the first time text is drawn (see [`load_default`]), which keeps
//! the library small and makes out-of-the-box text look native. Explicitly
//! loading a `.ttf` with `Graphics.newFont` always takes precedence.
//!
//! ## Fallback
//!
//! One face never covers everything. A UI font has no CJK, and almost nothing
//! outside a colour-emoji font has emoji, so a missing glyph used to rasterize
//! as a blank box with no recourse. Each [`FontRes`] therefore keeps a lazily
//! loaded chain of host faces ([`fallback_candidates`]) and consults it for any
//! codepoint its primary face lacks. The chain is shared by every font object
//! and loaded a face at a time, only as far as a missing character needs: a
//! Latin-only UI never pays for it, and one symbol the UI font lacks costs
//! the first face that has it, not every face the host has. Parsing a face
//! reads all its outlines, which for a CJK or emoji collection is a long
//! pause (a third of a second on a fast desktop, seconds on macOS's chain).
//!
//! ## Shaping
//!
//! Most text is drawn a character at a time: each character's glyph, at
//! the pen, kerned against the one before. Text that cannot be (Arabic,
//! whose letters join and take another form by where they are in a word;
//! Hebrew and Arabic, written right to left, mixed with Latin and digits
//! that are not; scripts whose marks sit over the letter before; and text
//! asking for OpenType features, such as tabular figures) is shaped
//! instead ([`FontRes::layout_shaped`]): put in display order by the
//! Unicode bidirectional algorithm ([`unicode_bidi`]), then shaped run by
//! run, a face at a time, by [`rustybuzz`]. A line is shaped only when it
//! has something that needs it, so Latin and CJK text costs what it did.
//!
//! A shaped glyph is a glyph of a face, not of a character. It is cached
//! and drawn as a character all the same: one from the last private use
//! plane (U+100000 on), given to it by the font object the first time it
//! is drawn there, with its place above or below the line kept in its
//! cached glyph. Everything that draws text (the glyph atlas, the GPU's
//! kept runs, the processor's blits) takes it as it takes any character.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use fontdue::{Font, FontSettings};
use unicode_bidi::BidiInfo;

use crate::raster::Mask;

/// Point size used when a size is not given.
pub const DEFAULT_SIZE: f64 = 13.0;

/// A rasterized glyph plus the metrics needed to position it.
pub struct Glyph {
    pub mask: Mask,
    /// Offset from the pen position to the mask's top-left corner.
    pub left: f64,
    pub top: f64,
    pub advance: f64,
}

/// A loaded typeface at one fixed point size — the equivalent of a Love2D
/// `Font` object.
pub struct FontRes {
    /// Shared with every other size of the same file: see [`shared_face`].
    face: Arc<Font>,
    /// The file `face` is the common part of, where it is one (see
    /// [`common_part`]): read when a character outside that part is drawn.
    whole: Option<String>,
    size: f32,
    ascent: f64,
    line_height: f64,
    cache: HashMap<char, Glyph>,
    /// The file the face was read from: what shaping reads, as the whole
    /// file (`whole`) where the face is its common part.
    path: String,
    /// OpenType features every line is shaped with ([`FontRes::set_features`]):
    /// with any, every line is shaped.
    features: Vec<rustybuzz::Feature>,
    /// The glyphs shaping has drawn in this font, by face, glyph and place
    /// above the line: the character each is cached and drawn as.
    shaped: HashMap<(usize, u16, i32), char>,
}

impl FontRes {
    /// The face in the file at `path`, at `size`. The file is read and
    /// parsed the first time only: every size after takes the same parse.
    pub fn from_file(path: &str, size: f64) -> Result<Self, String> {
        let size = size.clamp(1.0, 512.0) as f32;
        if size > SHARED_LIMIT {
            // Too large for the shared parse to draw well: one of its own.
            let face = Arc::new(parse_face(&read_font(path)?, size)?);
            return Ok(Self::with_face(face, size, path));
        }
        if let Some(part) = common_part(path) {
            if let Ok(face) = shared_face(&part) {
                let mut font = Self::with_face(face, size, path);
                font.whole = Some(path.to_string());
                return Ok(font);
            }
        }
        Ok(Self::with_face(shared_face(path)?, size, path))
    }

    fn with_face(face: Arc<Font>, size: f32, path: &str) -> Self {
        // `horizontal_line_metrics` is absent on fonts without an `hhea`
        // table; fall back to the usual 80/20 split of the em box.
        let (ascent, line_height) = match face.horizontal_line_metrics(size) {
            Some(m) => (
                m.ascent as f64,
                (m.ascent - m.descent + m.line_gap).max(1.0) as f64,
            ),
            None => (size as f64 * 0.8, size as f64 * 1.2),
        };

        FontRes {
            face,
            whole: None,
            size,
            ascent,
            line_height,
            cache: HashMap::new(),
            path: path.to_string(),
            features: Vec::new(),
            shaped: HashMap::new(),
        }
    }

    /// Shape every line with these OpenType features, written as CSS
    /// writes them, separated by commas or spaces: "tnum" (tabular
    /// figures), "smcp", "liga=0", "ss01". Unknown ones are left out;
    /// "" for none, which leaves text unshaped unless it needs shaping.
    pub fn set_features(&mut self, features: &str) {
        self.features = features
            .split([',', ' '])
            .filter(|f| !f.is_empty())
            .filter_map(|f| f.parse::<rustybuzz::Feature>().ok())
            .collect();
    }

    /// Distance from the top of a line to its baseline.
    pub fn ascent(&self) -> f64 {
        self.ascent
    }

    /// Baseline-to-baseline distance — what `Graphics.getFontHeight` reports
    /// and what `printf` advances by per line.
    pub fn height(&self) -> f64 {
        self.line_height
    }

    /// Rasterize `ch` if it isn't cached yet, falling back to another face when
    /// the primary one has no glyph for it.
    fn ensure(&mut self, ch: char) {
        if self.cache.contains_key(&ch) {
            return;
        }

        // The primary face wins whenever it can draw the character at all;
        // only a genuine miss consults the chain, and a miss everywhere falls
        // back to the primary's `.notdef` so something visible is drawn.
        // A character that draws nothing (a variation selector, a joiner)
        // and the face does not have: nothing, and no room, rather than a
        // search of the other faces, which read a whole one for it.
        if is_invisible(ch) && !self.face.has_glyph(ch) {
            let glyph = Glyph {
                mask: Mask {
                    data: Vec::new(),
                    w: 0,
                    h: 0,
                },
                left: 0.0,
                top: 0.0,
                advance: 0.0,
            };
            self.cache.insert(ch, glyph);
            return;
        }

        let fallback;
        let source: &Font = if self.face.has_glyph(ch) {
            &self.face
        } else {
            // The rest of the same face first, where this is its common
            // part: the same letterforms, and the same widths.
            let whole = self.whole.as_deref().and_then(|path| whole_with(path, ch));
            fallback = whole.or_else(|| fallback_for(ch));
            fallback.as_deref().unwrap_or(&self.face)
        };

        let (metrics, data) = source.rasterize(ch, self.size);
        let glyph = Glyph {
            mask: Mask {
                data,
                w: metrics.width,
                h: metrics.height,
            },
            left: metrics.xmin as f64,
            // fontdue reports `ymin` from the baseline upward; the mask's top
            // edge sits `height + ymin` above it.
            top: -((metrics.height as i32 + metrics.ymin) as f64),
            advance: metrics.advance_width as f64,
        };
        self.cache.insert(ch, glyph);
    }

    pub fn glyph(&self, ch: char) -> Option<&Glyph> {
        self.cache.get(&ch)
    }

    /// Kerning adjustment to apply between two adjacent glyphs.
    ///
    /// Only the primary face is asked: a kern pair spanning two different
    /// faces is not a pair either face knows about.
    fn kern(&self, a: char, b: char) -> f64 {
        if !(self.face.has_glyph(a) && self.face.has_glyph(b)) {
            return 0.0;
        }
        self.face.horizontal_kern(a, b, self.size).unwrap_or(0.0) as f64
    }

    /// Lay a single line out into `(char, pen_x)` pairs, caching every glyph it
    /// touches. Returns the line's total advance width.
    ///
    /// `out` is cleared first and reused, so a frame of text costs no
    /// allocation once the buffer has grown.
    pub fn layout_into(&mut self, text: &str, out: &mut Vec<(char, f64)>) -> f64 {
        out.clear();
        if self.wants_shaping(text) {
            return self.layout_shaped(text, out);
        }
        out.reserve(text.len());
        let mut pen = 0.0;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if ch == '\r' {
                continue;
            }
            self.ensure(ch);
            if let Some(p) = prev {
                pen += self.kern(p, ch);
            }
            out.push((ch, pen));
            pen += self.cache[&ch].advance;
            prev = Some(ch);
        }
        pen
    }

    /// [`FontRes::layout_into`] with its own buffer, for callers that only want
    /// the pairs once.
    #[cfg(test)]
    pub fn layout(&mut self, text: &str) -> (Vec<(char, f64)>, f64) {
        let mut out = Vec::new();
        let width = self.layout_into(text, &mut out);
        (out, width)
    }

    /// The advance width of one line, without recording glyph positions.
    ///
    /// Layout is run for every text view on every frame, and measurement is
    /// most of it — this is the same arithmetic with nothing to write down.
    pub fn measure_line(&mut self, text: &str) -> f64 {
        if self.wants_shaping(text) {
            let mut glyphs = Vec::new();
            return self.layout_shaped(text, &mut glyphs);
        }
        let mut pen = 0.0;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if ch == '\r' {
                continue;
            }
            self.ensure(ch);
            if let Some(p) = prev {
                pen += self.kern(p, ch);
            }
            pen += self.cache[&ch].advance;
            prev = Some(ch);
        }
        pen
    }

    /// Whether `text` is shaped rather than laid out a character at a time.
    fn wants_shaping(&self, text: &str) -> bool {
        !self.features.is_empty() || (!text.is_ascii() && text.chars().any(needs_shaping))
    }

    /// Lay a line out shaped (see the module's notes): in display order,
    /// a run of one direction at a time, each a face at a time.
    fn layout_shaped(&mut self, text: &str, out: &mut Vec<(char, f64)>) -> f64 {
        let owned;
        let text = if text.contains('\r') {
            owned = text.replace('\r', "");
            owned.as_str()
        } else {
            text
        };
        let mut pen = 0.0;
        let bidi = BidiInfo::new(text, None);
        for para in &bidi.paragraphs {
            let (levels, runs) = bidi.visual_runs(para, para.range.clone());
            for run in runs {
                let rtl = levels[run.start].is_rtl();
                let mut pieces = self.pieces(&text[run.clone()]);
                // The pieces of a run written right to left go right to
                // left too.
                if rtl {
                    pieces.reverse();
                }
                for (path, range) in pieces {
                    let piece = &text[run.start + range.start..run.start + range.end];
                    pen = self.shape_piece(&path, piece, rtl, pen, out);
                }
            }
        }
        pen
    }

    /// `run` split where the face drawing it changes, with each piece's
    /// face file: this font's (the whole file, where it is a common part)
    /// wherever it has the character, else the first fallback that has.
    /// Characters with no glyph of their own (joiners, direction marks)
    /// stay with the piece they are in.
    fn pieces(&self, run: &str) -> Vec<(String, std::ops::Range<usize>)> {
        let own = self.whole.clone().unwrap_or_else(|| self.path.clone());
        let mut pieces: Vec<(String, std::ops::Range<usize>)> = Vec::new();
        for (at, ch) in run.char_indices() {
            let end = at + ch.len_utf8();
            let path = if is_invisible(ch) {
                None
            } else if self.face.has_glyph(ch) || self.whole.as_deref().and_then(|w| whole_with(w, ch)).is_some() {
                Some(own.clone())
            } else {
                Some(fallback_path_for(ch).map(str::to_string).unwrap_or_else(|| own.clone()))
            };
            match (pieces.last_mut(), path) {
                (Some(last), None) => last.1.end = end,
                (Some(last), Some(path)) if last.0 == path => last.1.end = end,
                (_, path) => pieces.push((path.unwrap_or_else(|| own.clone()), at..end)),
            }
        }
        pieces
    }

    /// Shape `piece`, all in the face in the file at `path` and one
    /// direction, onto `out` from `pen`; where the pen ends.
    fn shape_piece(&mut self, path: &str, piece: &str, rtl: bool, mut pen: f64, out: &mut Vec<(char, f64)>) -> f64 {
        let Some((slot, raster)) = shaping_face(path) else {
            return pen;
        };
        let faces = SHAPING.lock().unwrap_or_else(|e| e.into_inner());
        let face = &faces[slot].face;
        let mut buffer = rustybuzz::UnicodeBuffer::new();
        buffer.push_str(piece);
        buffer.set_direction(if rtl {
            rustybuzz::Direction::RightToLeft
        } else {
            rustybuzz::Direction::LeftToRight
        });
        buffer.guess_segment_properties();
        let shaped = rustybuzz::shape(face, &self.features, buffer);
        let scale = self.size as f64 / face.units_per_em() as f64;
        let placed: Vec<(u16, f64, f64, f64)> = shaped
            .glyph_infos()
            .iter()
            .zip(shaped.glyph_positions())
            .map(|(info, at)| {
                (
                    info.glyph_id as u16,
                    at.x_offset as f64 * scale,
                    -(at.y_offset as f64) * scale,
                    at.x_advance as f64 * scale,
                )
            })
            .collect();
        drop(faces);
        for (glyph, dx, dy, advance) in placed {
            if let Some(key) = self.shaped_glyph(slot, glyph, dy, &raster) {
                out.push((key, pen + dx));
            }
            pen += advance;
        }
        pen
    }

    /// The character glyph `glyph` of the face in `slot` is drawn as, `dy`
    /// below the line (above where negative), rasterized and cached the
    /// first time; none once the private use plane is used up.
    fn shaped_glyph(&mut self, slot: usize, glyph: u16, dy: f64, raster: &Font) -> Option<char> {
        // To a quarter of a pixel: a mark's place, not each fraction of it.
        let lift = (dy * 4.0).round() as i32;
        if let Some(&key) = self.shaped.get(&(slot, glyph, lift)) {
            return Some(key);
        }
        let key = char::from_u32(SHAPED_FIRST + self.shaped.len() as u32).filter(|c| (*c as u32) <= SHAPED_LAST)?;
        let (metrics, data) = raster.rasterize_indexed(glyph, self.size);
        self.cache.insert(
            key,
            Glyph {
                mask: Mask {
                    data,
                    w: metrics.width,
                    h: metrics.height,
                },
                left: metrics.xmin as f64,
                top: -((metrics.height as i32 + metrics.ymin) as f64) + lift as f64 / 4.0,
                advance: metrics.advance_width as f64,
            },
        );
        self.shaped.insert((slot, glyph, lift), key);
        Some(key)
    }

    /// The character the glyph `ch` stands alone as was drawn as, shaped
    /// in this font: for tests, which know the letter, not the glyph.
    #[cfg(test)]
    fn shaped_char_of(&mut self, ch: char) -> Option<char> {
        let path = self.whole.clone().unwrap_or_else(|| self.path.clone());
        let (slot, raster) = shaping_face(&path)?;
        let glyph = raster.lookup_glyph_index(ch);
        self.shaped.iter().find(|((s, g, _), _)| *s == slot && *g == glyph).map(|(_, &key)| key)
    }

    /// The advance width of `text`, taking the widest line.
    pub fn measure(&mut self, text: &str) -> f64 {
        text.split('\n')
            .map(|line| self.measure_line(line))
            .fold(0.0, f64::max)
    }

    /// Where each line of `text` starts, as an editor breaks it: at every
    /// newline, and (`soft`) where a line would pass `limit` pixels, after
    /// the last space on it or, with none, in the middle of the word.
    /// Positions count characters from 1; the first is always 1.
    ///
    /// For text that is edited, where a caret's position has to be turned
    /// into a line and back: every character stays on a line (a break
    /// swallows nothing), which the lines `wrap` gives do not promise. One
    /// pass with a running width: a page of text is measured once, not
    /// once for every character on it.
    pub fn wrap_starts(&mut self, text: &str, limit: f64, soft: bool) -> Vec<i64> {
        let chars: Vec<char> = text.chars().collect();
        let mut starts = vec![1];
        let soft = soft && limit.is_finite();
        let (mut line_start, mut last_break) = (0usize, None::<usize>);
        let (mut pen, mut prev) = (0.0, None::<char>);
        let mut i = 0;
        while i < chars.len() {
            let ch = chars[i];
            if ch == '\n' {
                starts.push(i as i64 + 2);
                (line_start, last_break, pen, prev) = (i + 1, None, 0.0, None);
                i += 1;
                continue;
            }
            if ch == ' ' {
                last_break = Some(i);
            }
            if soft {
                // The width of the line so far, as `measure_line` adds it.
                if ch != '\r' {
                    self.ensure(ch);
                    if let Some(p) = prev {
                        pen += self.kern(p, ch);
                    }
                    pen += self.cache[&ch].advance;
                    prev = Some(ch);
                }
                if pen > limit && i > line_start {
                    let at = match last_break {
                        Some(space) if space > line_start => space + 1,
                        _ => i,
                    };
                    starts.push(at as i64 + 1);
                    (line_start, last_break, pen, prev) = (at, None, 0.0, None);
                    // From the new line's first character, measured anew.
                    i = at;
                    continue;
                }
            }
            i += 1;
        }
        starts
    }

    /// Greedy line breaking at `limit` pixels, honouring explicit newlines.
    ///
    /// Breaks fall after spaces and between wide (CJK, kana, hangul, emoji)
    /// characters — scripts that are written without spaces used to produce a
    /// single unbreakable "word" per paragraph and never wrapped at all. A
    /// Latin word longer than `limit` is still left overlong on its own line
    /// rather than split mid-word, matching Love2D's `printf`.
    pub fn wrap_into(&mut self, text: &str, limit: f64, out: &mut WrapBuf) {
        out.begin();

        // Taken out of `out` so the unit list is a reused buffer rather than a
        // fresh allocation on every `printf`.
        let mut units = std::mem::take(&mut out.units);
        for paragraph in text.split('\n') {
            if limit <= 0.0 {
                let line = out.push();
                line.text.push_str(paragraph);
                line.ends_paragraph = true;
                continue;
            }

            break_units(paragraph, &mut units);

            let mut current_w = 0.0;
            let mut started = false;
            let mut emitted = 0usize;

            for &(start, end) in units.iter() {
                let unit = &paragraph[start..end];
                let w = self.measure_line(unit);
                // Measure without the trailing space, so a space that only
                // falls at the edge never pushes the line over.
                let trimmed_w = self.measure_line(unit.trim_end());

                if started && current_w + trimmed_w > limit {
                    trim_trailing(out.last_mut());
                    let line = out.push();
                    line.text.push_str(unit);
                    line.ends_paragraph = false;
                    current_w = w;
                    emitted += 1;
                } else {
                    if !started {
                        out.push();
                        started = true;
                        emitted += 1;
                    }
                    out.last_mut().text.push_str(unit);
                    current_w += w;
                }
            }

            if emitted == 0 {
                // An empty paragraph is still a line — a blank one.
                out.push();
            }
            trim_trailing(out.last_mut());
            out.last_mut().ends_paragraph = true;
        }
        out.units = units;
    }

    /// [`FontRes::wrap_into`] returning plain strings, for callers that only
    /// want the text.
    #[cfg(test)]
    pub fn wrap(&mut self, text: &str, limit: f64) -> Vec<String> {
        let mut buf = WrapBuf::default();
        self.wrap_into(text, limit, &mut buf);
        buf.lines().iter().map(|l| l.text.clone()).collect()
    }
}

/// Parse a face, retrying as a collection member if the first attempt fails.
///
/// macOS ships most of its wide-coverage faces as `.ttc` collections, and
/// fontdue reads one member at a time, so a plain parse of the container is not
/// enough.
fn parse_face(bytes: &[u8], size: f32) -> Result<Font, String> {
    let settings = FontSettings {
        scale: size,
        ..FontSettings::default()
    };
    Font::from_bytes(bytes, settings).map_err(|e| format!("could not parse font: {e}"))
}

/// The common part of the face in `path`, where there is one: the file
/// beside it named the same with `.common` before its ending
/// (`Sans.common.ttf` for `Sans.ttf`).
///
/// A file holding only the characters most text is made of, cut from the
/// whole one with its outlines, widths and kerning as they were. Parsing
/// reads every outline in a file ([`shared_face`]), and a program reads
/// its fonts as it starts: the common part is a tenth of the outlines and
/// a tenth of the wait, and the whole file is read only when a character
/// outside it is drawn, if one ever is. What is drawn is the same either
/// way.
fn common_part(path: &str) -> Option<String> {
    let file = std::path::Path::new(path);
    let ending = file.extension()?.to_str()?;
    let part = file.with_extension(format!("common.{ending}"));
    part.is_file().then(|| part.to_string_lossy().into_owned())
}

/// Whether every character of the face in `path` is as wide as every
/// other ("i" as wide as "M"), as a terminal's text needs: read from the
/// file's tables alone, none of its outlines, so a program can ask it of
/// every font there is without parsing them all.
pub(crate) fn is_monospaced(path: &str) -> Result<bool, String> {
    let bytes = read_font(path)?;
    let face = rustybuzz::ttf_parser::Face::parse(&bytes, 0).map_err(|e| format!("could not parse font: {e}"))?;
    let advance = |ch: char| face.glyph_index(ch).and_then(|id| face.glyph_hor_advance(id));
    Ok(match (advance('i'), advance('M')) {
        (Some(narrow), Some(wide)) => narrow == wide && wide > 0,
        _ => false,
    })
}

fn read_font(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("could not read font `{path}`: {e}"))
}

/// The size shared faces are parsed for, and the largest size drawn from
/// one. fontdue fits a face's curves to the size it is parsed for: smaller
/// text drawn from it looks the same, larger text shows the fit, so the
/// parse is for large text (a lock screen's clock) and anything well past
/// it gets a parse of its own.
const SHARED_SCALE: f32 = 96.0;
const SHARED_LIMIT: f32 = 144.0;

/// The faces parsed so far, by file.
static FACES: Mutex<Vec<(String, Arc<Font>)>> = Mutex::new(Vec::new());

/// The face in the file at `path`, parsed the first time it is asked for
/// and shared from then on.
///
/// Parsing reads every outline in the file, whatever is drawn after: a UI
/// face is thousands of glyphs, a few hundredths of a second on a desktop
/// and a third of a second on a netbook. A font object is a face *at a
/// size*, and a UI asks for a handful of sizes, each of which used to parse
/// the file again — a pause the first time a menu, a dialog or a lock
/// screen showed text at a size not seen before. Rasterizing takes the size
/// it draws at, so one parse serves them all.
fn shared_face(path: &str) -> Result<Arc<Font>, String> {
    let mut faces = FACES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, face)) = faces.iter().find(|(file, _)| file == path) {
        return Ok(face.clone());
    }
    let face = Arc::new(parse_face(&read_font(path)?, SHARED_SCALE)?);
    faces.push((path.to_string(), face.clone()));
    Ok(face)
}

/// A fallback face, in [`fallback_candidates`] order, as far as it has been
/// looked at: not there (missing, or not a font), its map of characters
/// alone, or parsed whole once a character it has was asked for.
enum Fallback {
    Missing,
    Mapped(Vec<u8>),
    Parsed(Arc<Font>),
}

/// The host's fallback faces, as far as they have been needed.
static FALLBACKS: Mutex<Vec<Fallback>> = Mutex::new(Vec::new());

/// The first fallback face that has `ch`, parsing only that one: the
/// others are asked from their maps of characters, which are a few
/// kilobytes of the file where parsing reads all of it (a CJK face is
/// tens of megabytes, a second and more on a tablet's processor).
fn fallback_for(ch: char) -> Option<Arc<Font>> {
    #[cfg(test)]
    LOOKED_FURTHER.with(|n| n.set(n.get() + 1));
    fallback_from(fallback_files(), &FALLBACKS, ch)
}

/// The fallback faces' files in the order they are asked, each one's
/// common part (see [`common_part`]) before it where there is one: a key's
/// label (⇧, ⌫, ⏎) is in DejaVu Sans's few hundred common outlines, and
/// parsing its six thousand for it held the on-screen keyboard's first
/// frame for 400 ms on a tablet.
fn fallback_files() -> &'static [&'static str] {
    static FILES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    FILES.get_or_init(|| {
        let mut files = Vec::new();
        for &path in fallback_candidates() {
            if let Some(part) = common_part(path) {
                files.push(&*Box::leak(part.into_boxed_str()));
            }
            files.push(path);
        }
        files
    })
}

fn fallback_from(candidates: &[&str], chain: &Mutex<Vec<Fallback>>, ch: char) -> Option<Arc<Font>> {
    let mut chain = chain.lock().unwrap_or_else(|e| e.into_inner());
    for (i, path) in candidates.iter().enumerate() {
        if chain.len() <= i {
            chain.push(character_map(path).map_or(Fallback::Missing, Fallback::Mapped));
        }
        match &chain[i] {
            Fallback::Parsed(face) if face.has_glyph(ch) => return Some(face.clone()),
            Fallback::Mapped(map) if maps(map, ch) => {
                // The shared parse: a fallback may be the very file the
                // UI's own face came from (a symbol no face has ends up
                // asking them all), and that must not parse it a second time.
                match parsed_for(path, ch) {
                    Ok(face) => {
                        chain[i] = Fallback::Parsed(face.clone());
                        if face.has_glyph(ch) {
                            return Some(face);
                        }
                    }
                    Err(_) => chain[i] = Fallback::Missing,
                }
            }
            _ => {}
        }
    }
    None
}

/// The character map (`cmap`) of the first face in the font file at `path`,
/// read without the rest of the file; `None` where there is none to read.
fn character_map(path: &str) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    use rustybuzz::ttf_parser::{RawFace, Tag};

    let mut file = std::fs::File::open(path).ok()?;
    // The tables' directory is at the start (after a collection's list of
    // faces, which is short).
    let mut head = vec![0u8; 64 * 1024];
    let read = file.read(&mut head).ok()?;
    head.truncate(read);
    let raw = RawFace::parse(&head, 0).ok()?;
    let cmap = Tag::from_bytes(b"cmap");
    let record = raw.table_records.into_iter().find(|record| record.tag == cmap)?;
    let mut map = vec![0u8; record.length as usize];
    file.seek(SeekFrom::Start(u64::from(record.offset))).ok()?;
    file.read_exact(&mut map).ok()?;
    Some(map)
}

/// The whole face in `path`, of which a font is the common part, where it
/// has `ch`: parsed only then, its map of characters asked first (a symbol
/// it does not have either goes on to the fallbacks without it).
fn whole_with(path: &str, ch: char) -> Option<Arc<Font>> {
    #[cfg(test)]
    LOOKED_FURTHER.with(|n| n.set(n.get() + 1));
    static MAPS: Mutex<Vec<(String, Option<Vec<u8>>)>> = Mutex::new(Vec::new());
    let has = {
        let mut known = MAPS.lock().unwrap_or_else(|e| e.into_inner());
        if !known.iter().any(|(file, _)| file == path) {
            known.push((path.to_string(), character_map(path)));
        }
        let (_, map) = known.iter().find(|(file, _)| file == path)?;
        // No map to read: the parse is what tells.
        map.as_ref().is_none_or(|map| maps(map, ch))
    };
    if !has {
        return None;
    }
    parsed_for(path, ch).ok().filter(|face| face.has_glyph(ch))
}

#[cfg(test)]
thread_local! {
    /// How many characters were looked for past the face itself, on this
    /// thread.
    static LOOKED_FURTHER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`shared_face`], for a whole face or a fallback read because `ch` was
/// drawn: the first read of each file is said on standard error (into the
/// session's log, and so the report): which file, for which character,
/// and what it took, since a whole face is megabytes held for as long as
/// the program runs.
fn parsed_for(path: &str, ch: char) -> Result<Arc<Font>, String> {
    let known = FACES.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(file, _)| file == path);
    let start = std::time::Instant::now();
    let face = shared_face(path)?;
    if !known {
        eprintln!("{}", read_note(path, ch, face.glyph_count(), start.elapsed()));
    }
    Ok(face)
}

/// What [`parsed_for`] says of a font file it read.
fn read_note(path: &str, ch: char, outlines: u16, took: std::time::Duration) -> String {
    format!(
        "shine: read {path} for U+{:04X} ({outlines} outlines, {:.0} ms)",
        ch as u32,
        took.as_secs_f64() * 1000.0
    )
}

/// Whether the character map `map` (see [`character_map`]) has `ch`.
fn maps(map: &[u8], ch: char) -> bool {
    let Some(table) = rustybuzz::ttf_parser::cmap::Table::parse(map) else {
        return false;
    };
    table
        .subtables
        .into_iter()
        .any(|subtable| subtable.is_unicode() && subtable.glyph_index(u32::from(ch)).is_some())
}

/// The file of the first fallback face that has `ch`.
fn fallback_path_for(ch: char) -> Option<&'static str> {
    let face = fallback_for(ch)?;
    let candidates = fallback_files();
    let chain = FALLBACKS.lock().unwrap_or_else(|e| e.into_inner());
    chain
        .iter()
        .position(|f| matches!(f, Fallback::Parsed(f) if Arc::ptr_eq(f, &face)))
        .map(|i| candidates[i])
}

/// The characters shaped glyphs are drawn as: the last private use plane.
const SHAPED_FIRST: u32 = 0x10_0000;
const SHAPED_LAST: u32 = 0x10_FFFD;

/// A face as shaping reads it: its file, kept for as long as the program
/// runs (a face is shaped with for as long as text in it is drawn).
struct ShapingFace {
    path: String,
    face: rustybuzz::Face<'static>,
}

/// The faces shaped with so far, by slot: read the first time a line
/// needs one, so a program that draws no such text reads none.
static SHAPING: Mutex<Vec<ShapingFace>> = Mutex::new(Vec::new());

/// The slot of the face in the file at `path` among [`SHAPING`]'s, read
/// the first time; and the face it is rasterized from, whose glyphs are
/// numbered as the shaper's are (the same file).
fn shaping_face(path: &str) -> Option<(usize, Arc<Font>)> {
    let raster = shared_face(path).ok()?;
    let mut faces = SHAPING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = faces.iter().position(|f| f.path == path) {
        return Some((slot, raster));
    }
    let bytes: &'static [u8] = Box::leak(read_font(path).ok()?.into_boxed_slice());
    let face = rustybuzz::Face::from_slice(bytes, 0)?;
    faces.push(ShapingFace { path: path.to_string(), face });
    Some((faces.len() - 1, raster))
}

/// Whether `ch` needs a line shaped: a letter of a script written right
/// to left, or one whose letters join or reorder, or a mark set over the
/// letter before, or a mark that changes the direction or joining.
fn needs_shaping(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x08FF
            | 0x0900..=0x0DFF
            | 0x0E00..=0x0FFF
            | 0x1000..=0x109F
            | 0x1780..=0x17FF
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200C..=0x200F
            | 0x202A..=0x202E
            | 0x2066..=0x2069
            | 0x20D0..=0x20FF
            | 0xFB1D..=0xFDFF
            | 0xFE20..=0xFE2F
            | 0xFE70..=0xFEFF
            | 0x10800..=0x10FFF
            | 0x1E800..=0x1EFFF
    )
}

/// Characters drawn as nothing: those that steer shaping (joiners,
/// direction marks and isolates, the byte order mark) and variation
/// selectors (`◀︎` is `◀` and U+FE0E, "as text"). Never looked for in
/// another face: one was read whole for U+FE0E alone.
fn is_invisible(ch: char) -> bool {
    matches!(
        ch as u32,
        0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2069 | 0xFEFF | 0xFE00..=0xFE0F | 0xE0100..=0xE01EF
    )
}

/// Drop a line's trailing spaces, which are layout artefacts rather than text.
fn trim_trailing(line: &mut WrapLine) {
    let trimmed = line.text.trim_end().len();
    line.text.truncate(trimmed);
}

/// One line produced by wrapping.
#[derive(Default)]
pub struct WrapLine {
    pub text: String,
    /// True for the last line of a paragraph — the one justification skips,
    /// since stretching it would leave a short final line spread edge to edge.
    pub ends_paragraph: bool,
}

/// A reusable buffer of wrapped lines.
///
/// Like [`crate::geom::PathSet`], `begin` rewinds without freeing, so the
/// `String` allocations survive from frame to frame.
#[derive(Default)]
pub struct WrapBuf {
    lines: Vec<WrapLine>,
    used: usize,
    /// Break-unit byte ranges, kept here purely so wrapping reuses the buffer.
    units: Vec<(usize, usize)>,
}

impl WrapBuf {
    pub fn begin(&mut self) {
        self.used = 0;
    }

    pub fn push(&mut self) -> &mut WrapLine {
        if self.used == self.lines.len() {
            self.lines.push(WrapLine::default());
        }
        let i = self.used;
        self.used += 1;
        self.lines[i].text.clear();
        self.lines[i].ends_paragraph = false;
        &mut self.lines[i]
    }

    /// The line currently being built. Only called after a `push`.
    fn last_mut(&mut self) -> &mut WrapLine {
        &mut self.lines[self.used - 1]
    }

    pub fn lines(&self) -> &[WrapLine] {
        &self.lines[..self.used]
    }
}

// ---------------------------------------------------------------------------
// Line breaking
// ---------------------------------------------------------------------------

/// Split a paragraph into the smallest units a line break may fall between.
///
/// A run of Latin text up to and including its trailing space is one unit; each
/// wide character is a unit of its own. Opening and closing brackets are kept
/// attached to their neighbour so a line never starts with `。` or ends with
/// `「`.
fn break_units(text: &str, out: &mut Vec<(usize, usize)>) {
    out.clear();
    if text.is_empty() {
        return;
    }

    let mut start = 0usize;
    let mut prev: Option<char> = None;

    for (i, ch) in text.char_indices() {
        if i == 0 {
            prev = Some(ch);
            continue;
        }
        let previous = prev.expect("set on the first character");

        // A break may fall here when the previous character ended a unit, or
        // this one starts a new wide unit.
        let after_space = previous == ' ';
        let wide_boundary =
            (is_wide(ch) || is_wide(previous)) && !no_break_before(ch) && !no_break_after(previous);
        if after_space || wide_boundary {
            out.push((start, i));
            start = i;
        }
        prev = Some(ch);
    }
    out.push((start, text.len()));
}

/// Characters written without spaces, where a break may fall between any two.
fn is_wide(ch: char) -> bool {
    matches!(ch as u32,
        0x1100..=0x115F      // Hangul Jamo
        | 0x2E80..=0x2FFF    // CJK radicals, Kangxi
        | 0x3040..=0x33FF    // kana, bopomofo, compatibility
        | 0x3400..=0x4DBF    // unified ideographs extension A
        | 0x4E00..=0x9FFF    // unified ideographs
        | 0xA000..=0xA4CF    // Yi
        | 0xAC00..=0xD7A3    // Hangul syllables
        | 0xF900..=0xFAFF    // compatibility ideographs
        | 0xFE30..=0xFE6F    // CJK compatibility forms
        | 0xFF01..=0xFF60    // fullwidth forms
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1FAFF  // emoji and pictographs
        | 0x20000..=0x2FA1F  // ideographs, later planes
    )
}

/// Closing punctuation, which may not begin a line.
fn no_break_before(ch: char) -> bool {
    matches!(
        ch,
        '。' | '、'
            | '，'
            | '．'
            | '！'
            | '？'
            | '：'
            | '；'
            | '」'
            | '』'
            | '）'
            | '】'
            | '〕'
            | '》'
            | '〉'
            | '〞'
            | 'ー'
            | '～'
            | '…'
    )
}

/// Opening punctuation, which may not end a line.
fn no_break_after(ch: char) -> bool {
    matches!(ch, '「' | '『' | '（' | '【' | '〔' | '《' | '〈' | '〝')
}

// ---------------------------------------------------------------------------
// Host typefaces
// ---------------------------------------------------------------------------

/// Load a typeface from the host OS, trying the usual UI faces in order.
///
/// Returns `None` when nothing suitable is installed, in which case text calls
/// report an actionable error pointing at `Graphics.newFont`.
pub fn load_default(size: f64) -> Option<FontRes> {
    default_font_candidates()
        .iter()
        .find_map(|path| FontRes::from_file(path, size).ok())
}

fn default_font_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &[
            r"C:\Windows\Fonts\segoeui.ttf",
            r"C:\Windows\Fonts\arial.ttf",
            r"C:\Windows\Fonts\tahoma.ttf",
            r"C:\Windows\Fonts\verdana.ttf",
            r"C:\Windows\Fonts\calibri.ttf",
        ]
    }
    #[cfg(target_os = "macos")]
    {
        &[
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/System/Library/Fonts/SFNSText.ttf",
            "/Library/Fonts/Arial.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
        ]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            // WSL installs usually have the Windows font directory mounted.
            "/mnt/c/Windows/Fonts/segoeui.ttf",
            "/mnt/c/Windows/Fonts/arial.ttf",
        ]
    }
}

/// Wide-coverage faces consulted for codepoints the primary face lacks.
///
/// Ordered so the most complete face wins, as far as the cost of parsing
/// allows: symbol faces first (small, and they have the UI's symbols: arrows,
/// keys, shapes), then a pan-Unicode face, then the per-script ones, which
/// are large, then emoji. The chain is parsed only as far as a character
/// needs, so a symbol never costs a CJK collection. Missing files are
/// skipped, so listing a face the host does not have costs one failed `read`.
fn fallback_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &[
            r"C:\Windows\Fonts\seguisym.ttf",
            r"C:\Windows\Fonts\msgothic.ttc",
            r"C:\Windows\Fonts\simsun.ttc",
            r"C:\Windows\Fonts\malgun.ttf",
            r"C:\Windows\Fonts\seguiemj.ttf",
        ]
    }
    #[cfg(target_os = "macos")]
    {
        &[
            "/System/Library/Fonts/Apple Symbols.ttf",
            "/Library/Fonts/Arial Unicode.ttf",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/AppleSDGothicNeo.ttc",
            "/System/Library/Fonts/Apple Color Emoji.ttc",
        ]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        &[
            "/usr/share/fonts/truetype/ancient-scripts/Symbola_hint.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            // WSL: the Windows symbol face, when its font folder is mounted.
            "/mnt/c/Windows/Fonts/seguisym.ttf",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
            "/usr/share/fonts/noto/NotoColorEmoji.ttf",
            "/mnt/c/Windows/Fonts/msgothic.ttc",
            "/mnt/c/Windows/Fonts/seguiemj.ttf",
        ]
    }
}

/// Horizontal alignment for `Graphics.printf`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
    Justify,
}

impl Align {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "left" => Ok(Align::Left),
            "center" | "centre" => Ok(Align::Center),
            "right" => Ok(Align::Right),
            "justify" => Ok(Align::Justify),
            other => Err(format!(
                "unknown alignment `{other}` (expected \"left\", \"center\", \
                 \"right\", or \"justify\")"
            )),
        }
    }

    /// The x offset of a `line_width`-wide line inside a `limit`-wide box.
    pub fn offset(self, line_width: f64, limit: f64) -> f64 {
        match self {
            // Justified lines start at the left edge; the slack goes into the
            // gaps between words rather than the margin (see `word_spacing`).
            Align::Left | Align::Justify => 0.0,
            Align::Center => (limit - line_width) * 0.5,
            Align::Right => limit - line_width,
        }
    }

    /// Extra advance to add at each space so the line fills `limit` exactly.
    ///
    /// Zero for every alignment but `justify`, and zero for the last line of a
    /// paragraph, which would otherwise be stretched across the full width.
    pub fn word_spacing(self, line: &WrapLine, line_width: f64, limit: f64) -> f64 {
        if self != Align::Justify || line.ends_paragraph {
            return 0.0;
        }
        let gaps = line.text.chars().filter(|&c| c == ' ').count();
        if gaps == 0 {
            return 0.0;
        }
        let slack = limit - line_width;
        if slack <= 0.0 {
            0.0
        } else {
            slack / gaps as f64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every text test needs a real typeface; skip rather than fail on a host
    /// with no fonts installed (bare CI containers).
    fn font(size: f64) -> Option<FontRes> {
        load_default(size)
    }

    /// DejaVu Sans, which has Hebrew and Arabic: none on a host without it.
    fn dejavu(size: f64) -> Option<FontRes> {
        FontRes::from_file("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", size).ok()
    }

    #[test]
    fn latin_is_not_shaped() {
        let Some(mut f) = font(16.0) else {
            return;
        };
        let (glyphs, _) = f.layout("Hello, world");
        assert!(glyphs.iter().all(|(ch, _)| (*ch as u32) < SHAPED_FIRST));
        assert!(f.shaped.is_empty());
    }

    #[test]
    fn hebrew_is_laid_out_right_to_left() {
        let Some(mut f) = dejavu(16.0) else {
            return;
        };
        // Shalom: shin, lamed, vav, final mem. Drawn from the left, the
        // last letter comes first.
        let (glyphs, width) = f.layout("\u{05E9}\u{05DC}\u{05D5}\u{05DD}");
        assert_eq!(glyphs.len(), 4);
        assert!(width > 0.0);
        let mem = f.shaped_char_of('\u{05DD}');
        let shin = f.shaped_char_of('\u{05E9}');
        assert_eq!(Some(glyphs[0].0), mem);
        assert_eq!(Some(glyphs[3].0), shin);
        // Left to right on the page all the same.
        assert!(glyphs.windows(2).all(|w| w[0].1 < w[1].1));
    }

    #[test]
    fn latin_before_hebrew_stays_first() {
        let Some(mut f) = dejavu(16.0) else {
            return;
        };
        let (glyphs, _) = f.layout("ab \u{05E9}\u{05DC}");
        // a, b, space, then lamed and shin, the Hebrew word reversed.
        assert_eq!(glyphs.len(), 5);
        assert_eq!(Some(glyphs[3].0), f.shaped_char_of('\u{05DC}'));
        assert_eq!(Some(glyphs[4].0), f.shaped_char_of('\u{05E9}'));
    }

    #[test]
    fn arabic_letters_join() {
        let Some(mut f) = dejavu(16.0) else {
            return;
        };
        // Beh alone, and beh three times: initial, medial and final forms,
        // three different glyphs, none of them the one standing alone.
        let (alone, _) = f.layout("\u{0628}");
        let (word, _) = f.layout("\u{0628}\u{0628}\u{0628}");
        assert_eq!(word.len(), 3);
        let forms: std::collections::HashSet<char> = word.iter().map(|g| g.0).collect();
        assert_eq!(forms.len(), 3);
        assert!(!forms.contains(&alone[0].0));
    }

    #[test]
    fn features_shape_latin_too() {
        let Some(mut f) = dejavu(16.0) else {
            return;
        };
        f.set_features("tnum");
        let (glyphs, _) = f.layout("10");
        assert_eq!(glyphs.len(), 2);
        assert!(glyphs.iter().all(|(ch, _)| (*ch as u32) >= SHAPED_FIRST));
    }

    #[test]
    fn every_size_of_a_file_shares_one_parse() {
        let (Some(small), Some(large)) = (font(12.0), font(72.0)) else {
            return;
        };
        assert!(Arc::ptr_eq(&small.face, &large.face));
        // Each still measures at its own size.
        assert!(large.height() > small.height() * 4.0);
    }

    /// A face in two files, in a folder of its own: `part` as the common
    /// part of `whole`. None on a host without the two fonts.
    fn in_two_parts(name: &str, part: &str, whole: &str) -> Option<String> {
        let dir = std::env::temp_dir().join(format!("shine-font-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::copy(part, dir.join("Face.common.ttf")).ok()?;
        std::fs::copy(whole, dir.join("Face.ttf")).ok()?;
        Some(dir.join("Face.ttf").to_string_lossy().into_owned())
    }

    #[test]
    fn a_face_with_a_common_part_starts_from_it_and_reads_the_rest_when_asked() {
        // Two faces that cannot be mistaken for each other: one whose
        // letters are all one width as the common part of one whose
        // letters are not.
        let fixed = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf";
        let sans = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
        let Some(path) = in_two_parts("parts", fixed, sans) else {
            return;
        };
        let (Ok(mut font), Ok(mut alone), Ok(mut whole)) = (
            FontRes::from_file(&path, 20.0),
            FontRes::from_file(fixed, 20.0),
            FontRes::from_file(sans, 20.0),
        ) else {
            return;
        };
        // What the common part has is drawn from it,
        assert_eq!(font.measure("iiii"), alone.measure("iiii"));
        assert_eq!(font.measure("iiii"), font.measure("mmmm"));
        assert_eq!(font.height(), alone.height());
        // and what it lacks from the whole file: a letter only the whole
        // one has is as wide as that one draws it.
        let Some(only) = ('\u{0531}'..'\u{0556}')
            .find(|&ch| whole.face.has_glyph(ch) && !alone.face.has_glyph(ch))
        else {
            return;
        };
        let text = only.to_string();
        assert_eq!(font.measure(&text), whole.measure(&text));
        assert!(font.measure(&text) > 0.0);
        // A size too large for a shared parse is the whole file's own.
        let huge = FontRes::from_file(&path, 300.0).unwrap();
        assert!(huge.whole.is_none());
        let _ = std::fs::remove_dir_all(std::path::Path::new(&path).parent().unwrap());
    }

    #[test]
    fn a_character_that_draws_nothing_takes_no_room_and_no_other_face() {
        // A face without the marks, as a font's common part is.
        let Some(mut font) = [
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        ]
        .iter()
        .filter_map(|path| FontRes::from_file(path, 16.0).ok())
        .find(|font| !font.face.has_glyph('\u{FE0E}') && !font.face.has_glyph('\u{200D}'))
        else {
            eprintln!("skipped: no face without the marks");
            return;
        };
        let mut laid = Vec::new();
        let plain = font.layout_into("ab", &mut laid);
        let before = LOOKED_FURTHER.with(|n| n.get());
        // Drawn as it is, and shaped (a joiner asks for shaping).
        let marked = font.layout_into("a\u{FE0E}b", &mut laid);
        let shaped = font.layout_into("a\u{200D}b\u{FE0E}", &mut laid);
        assert_eq!(plain, marked);
        assert!((plain - shaped).abs() < 0.5, "{plain} {shaped}");
        assert_eq!(LOOKED_FURTHER.with(|n| n.get()), before, "an invisible character was looked for in other faces");
    }

    #[test]
    fn a_font_read_for_a_character_is_said_with_what_it_took() {
        let note = read_note("/usr/share/fonts/Sans.ttf", 'Ω', 6253, std::time::Duration::from_millis(312));
        assert_eq!(note, "shine: read /usr/share/fonts/Sans.ttf for U+03A9 (6253 outlines, 312 ms)");
    }

    #[test]
    fn a_face_without_a_common_part_is_the_file_itself() {
        assert_eq!(common_part("/nowhere/at/all/Sans.ttf"), None);
        assert_eq!(common_part("/nowhere/at/all/Sans"), None);
        let Some(font) = font(12.0) else {
            return;
        };
        // (A host may have one beside its font: then it says which.)
        assert!(font.whole.is_none() || font.whole.as_deref().and_then(common_part).is_some());
    }

    #[test]
    fn text_too_large_for_the_shared_parse_gets_its_own() {
        let (Some(small), Some(huge)) = (font(12.0), font(300.0)) else {
            return;
        };
        assert!(!Arc::ptr_eq(&small.face, &huge.face));
    }

    #[test]
    fn align_offsets_position_the_line() {
        assert_eq!(Align::Left.offset(40.0, 100.0), 0.0);
        assert_eq!(Align::Center.offset(40.0, 100.0), 30.0);
        assert_eq!(Align::Right.offset(40.0, 100.0), 60.0);
    }

    #[test]
    fn align_parse_accepts_both_spellings_of_centre() {
        assert_eq!(Align::parse("center").unwrap(), Align::Center);
        assert_eq!(Align::parse("centre").unwrap(), Align::Center);
        assert!(Align::parse("middle").is_err());
    }

    #[test]
    fn measuring_is_monotonic_in_length() {
        let Some(mut f) = font(16.0) else { return };
        let short = f.measure("ab");
        let long = f.measure("abcdef");
        assert!(long > short, "{long} should exceed {short}");
    }

    #[test]
    fn empty_string_measures_zero() {
        let Some(mut f) = font(16.0) else { return };
        assert_eq!(f.measure(""), 0.0);
    }

    #[test]
    fn multiline_measure_takes_the_widest_line() {
        let Some(mut f) = font(16.0) else { return };
        let wide = f.measure("wwwwwwww");
        assert!((f.measure("i\nwwwwwwww") - wide).abs() < 0.01);
    }

    #[test]
    fn measure_line_agrees_with_layout() {
        let Some(mut f) = font(16.0) else { return };
        let (_, laid_out) = f.layout("the quick brown fox");
        assert!((f.measure_line("the quick brown fox") - laid_out).abs() < 1e-9);
    }

    #[test]
    fn fallbacks_are_parsed_only_as_far_as_a_character_needs() {
        let Some(found) = default_font_candidates()
            .iter()
            .find(|p| std::path::Path::new(p).exists())
        else {
            return;
        };
        let candidates = ["/no/such/face.ttf", found, "/no/later/face.ttc"];
        let chain = Mutex::new(Vec::new());

        // A face that has it: the chain stops there.
        assert!(fallback_from(&candidates, &chain, 'A').is_some());
        assert_eq!(chain.lock().unwrap().len(), 2);

        // Already parsed: nothing more is read.
        assert!(fallback_from(&candidates, &chain, 'B').is_some());
        assert_eq!(chain.lock().unwrap().len(), 2);

        // Nowhere: the rest is tried, once.
        assert!(fallback_from(&candidates, &chain, '\u{10FFFD}').is_none());
        assert_eq!(chain.lock().unwrap().len(), 3);
    }

    /// A fallback without the character asked for is not parsed: its map
    /// of characters says so, and the face that has it is the one read.
    #[test]
    fn a_fallback_without_the_character_is_not_parsed() {
        let mono = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf";
        let sans = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
        if !std::path::Path::new(mono).exists() || !std::path::Path::new(sans).exists() {
            eprintln!("skipped: DejaVu is not installed");
            return;
        }
        // In DejaVu Sans, not in its monospaced face: a dingbat.
        let ch = ('\u{2700}'..='\u{27BF}')
            .find(|&c| {
                let map = |p| character_map(p).is_some_and(|m| maps(&m, c));
                map(sans) && !map(mono)
            })
            .expect("a character only DejaVu Sans has");
        let candidates = [mono, sans];
        let chain = Mutex::new(Vec::new());
        assert!(fallback_from(&candidates, &chain, ch).is_some());
        let chain = chain.lock().unwrap();
        assert!(matches!(chain[0], Fallback::Mapped(_)), "the face without it was parsed");
        assert!(matches!(chain[1], Fallback::Parsed(_)));
    }

    #[test]
    fn line_height_is_positive_and_exceeds_ascent() {
        let Some(f) = font(20.0) else { return };
        assert!(f.height() > 0.0);
        assert!(f.height() >= f.ascent());
    }

    /// The line starts as they were first worked out: the width of the
    /// line so far measured afresh for every character.
    fn starts_plainly(font: &mut FontRes, text: &str, limit: f64, soft: bool) -> Vec<i64> {
        let chars: Vec<char> = text.chars().collect();
        let mut starts = vec![1i64];
        let (mut line_start, mut last_break, mut i) = (1usize, 0usize, 1usize);
        while i <= chars.len() {
            let ch = chars[i - 1];
            if ch == '\n' {
                starts.push(i as i64 + 1);
                line_start = i + 1;
                last_break = 0;
            } else {
                if ch == ' ' {
                    last_break = i;
                }
                if soft && limit.is_finite() {
                    let so_far: String = chars[line_start - 1..i].iter().collect();
                    if font.measure(&so_far) > limit && i > line_start {
                        let at = if last_break > line_start { last_break + 1 } else { i };
                        starts.push(at as i64);
                        line_start = at;
                        last_break = 0;
                        i = at - 1;
                    }
                }
            }
            i += 1;
        }
        starts
    }

    #[test]
    fn wrap_starts_are_what_measuring_every_prefix_gives() {
        let Some(mut font) = font(16.0) else { return };
        let text = "The quick brown fox  jumps over\nthe lazy dog.\n\nAVeryLongWordWithNoSpacesInItAtAllThatGoesOnAndOn and  then some, wider: WAVE Yo.\r\nend";
        for limit in [40.0, 75.0, 120.0, 400.0, f64::INFINITY] {
            for soft in [true, false] {
                assert_eq!(
                    font.wrap_starts(text, limit, soft),
                    starts_plainly(&mut font, text, limit, soft),
                    "limit {limit}, soft {soft}"
                );
            }
        }
        assert_eq!(font.wrap_starts("", 50.0, true), [1]);
        assert_eq!(font.wrap_starts("a\nb", 50.0, false), [1, 3]);
    }

    #[test]
    fn wrap_splits_on_the_limit() {
        let Some(mut f) = font(16.0) else { return };
        let text = "the quick brown fox jumps over the lazy dog";
        let lines = f.wrap(text, 80.0);
        assert!(lines.len() > 1, "expected wrapping, got {lines:?}");
        for line in &lines {
            // Single words may overflow; anything with a space must fit.
            if line.contains(' ') {
                assert!(f.measure(line) <= 80.0 + 0.5, "line too wide: {line:?}");
            }
        }
    }

    #[test]
    fn wrap_preserves_explicit_newlines() {
        let Some(mut f) = font(16.0) else { return };
        let lines = f.wrap("a\nb\nc", 10_000.0);
        assert_eq!(lines, vec!["a", "b", "c"]);
    }

    #[test]
    fn wrap_keeps_a_blank_line_blank() {
        let Some(mut f) = font(16.0) else { return };
        let lines = f.wrap("a\n\nb", 10_000.0);
        assert_eq!(lines, vec!["a", "", "b"]);
    }

    #[test]
    fn wrap_does_not_split_an_overlong_word() {
        let Some(mut f) = font(16.0) else { return };
        let lines = f.wrap("supercalifragilistic", 10.0);
        assert_eq!(lines, vec!["supercalifragilistic"]);
    }

    #[test]
    fn layout_advances_left_to_right() {
        let Some(mut f) = font(16.0) else { return };
        let (glyphs, width) = f.layout("abc");
        assert_eq!(glyphs.len(), 3);
        assert!(glyphs[0].1 < glyphs[1].1 && glyphs[1].1 < glyphs[2].1);
        assert!(width > glyphs[2].1);
    }

    #[test]
    fn layout_caches_the_glyphs_it_lays_out() {
        let Some(mut f) = font(16.0) else { return };
        f.layout("A");
        assert!(f.glyph('A').is_some());
        assert!(f.glyph('Z').is_none());
    }

    #[test]
    fn layout_into_reuses_its_buffer() {
        let Some(mut f) = font(16.0) else { return };
        let mut buf = Vec::new();
        f.layout_into("abcdef", &mut buf);
        let capacity = buf.capacity();

        // A shorter second line must not leave the first one's tail behind.
        f.layout_into("xy", &mut buf);
        assert_eq!(buf.len(), 2);
        assert_eq!(buf.capacity(), capacity);
    }

    // ── Line breaking ────────────────────────────────────────────────────

    fn units(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        break_units(text, &mut out);
        out.iter().map(|&(a, b)| text[a..b].to_string()).collect()
    }

    #[test]
    fn latin_breaks_after_spaces() {
        assert_eq!(units("one two three"), vec!["one ", "two ", "three"]);
    }

    #[test]
    fn each_wide_character_is_its_own_unit() {
        assert_eq!(units("日本語"), vec!["日", "本", "語"]);
    }

    #[test]
    fn a_latin_run_beside_wide_text_stays_whole() {
        assert_eq!(units("ab日本"), vec!["ab", "日", "本"]);
    }

    #[test]
    fn closing_punctuation_never_starts_a_unit() {
        // The full stop stays attached to the character it follows.
        assert_eq!(units("日。本"), vec!["日。", "本"]);
    }

    #[test]
    fn opening_punctuation_never_ends_a_unit() {
        assert_eq!(units("「日"), vec!["「日"]);
    }

    #[test]
    fn wide_text_wraps_where_spaced_text_would_not() {
        let Some(mut f) = font(16.0) else { return };
        // No spaces anywhere: the old space-only breaker produced one line.
        let text = "日本語のテキストは空白なしで折り返せるはずです";
        let lines = f.wrap(text, 60.0);
        assert!(lines.len() > 1, "expected wrapping, got {lines:?}");
    }

    // ── Justification ────────────────────────────────────────────────────

    #[test]
    fn justify_spreads_slack_across_the_gaps() {
        let line = WrapLine {
            text: "a b c".to_string(),
            ends_paragraph: false,
        };
        // Two gaps, 20px of slack.
        assert_eq!(Align::Justify.word_spacing(&line, 80.0, 100.0), 10.0);
    }

    #[test]
    fn justify_leaves_the_last_line_of_a_paragraph_alone() {
        let line = WrapLine {
            text: "a b c".to_string(),
            ends_paragraph: true,
        };
        assert_eq!(Align::Justify.word_spacing(&line, 80.0, 100.0), 0.0);
    }

    #[test]
    fn other_alignments_never_add_word_spacing() {
        let line = WrapLine {
            text: "a b c".to_string(),
            ends_paragraph: false,
        };
        for align in [Align::Left, Align::Center, Align::Right] {
            assert_eq!(align.word_spacing(&line, 80.0, 100.0), 0.0);
        }
    }
}

#[cfg(test)]
mod width_tests {
    use super::is_monospaced;

    /// The system's fonts this is tried on, where they are installed.
    fn installed(path: &str) -> Option<&str> {
        std::path::Path::new(path).exists().then_some(path)
    }

    #[test]
    fn a_monospaced_face_is_told_from_a_proportional_one() {
        let (Some(mono), Some(sans)) = (
            installed("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"),
            installed("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
        ) else {
            eprintln!("skipped: DejaVu is not installed");
            return;
        };
        assert_eq!(is_monospaced(mono), Ok(true));
        assert_eq!(is_monospaced(sans), Ok(false));
        assert!(is_monospaced("/nowhere/font.ttf").is_err());
    }
}
