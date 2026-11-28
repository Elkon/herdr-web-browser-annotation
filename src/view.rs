//! Live browser view in a terminal pane (herdr desktop and the herdr TUI): CDP
//! screencast frames drawn by `render`, an address bar with clickable buttons, and
//! mouse and keys forwarded to the page.

use crate::agent::{self, SendKind};
use crate::cdp::Cdp;
use crate::icons::{self, Icon, Rgb};
use crate::render::{self, Cells, IMAGE_ID, Renderer, SYNC_OFF, SYNC_ON};
use crate::state::{self, Config, Mode};
use crate::{R, chrome, page};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use crossterm::{cursor, execute, queue, terminal};
use serde_json::{Value, json};
use std::io::{Write, stdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

enum Msg {
    Frame {
        data: String,
        w: f64,
        h: f64,
    },
    Gone(String),
    /// An annotation finished: its status line.
    Annotated(String),
    /// Keyboard and mouse, read on their own thread so frames never wait for input.
    Input(Event),
}

/// What a stream shows: the page's emulated viewport (CSS px, headless only) and the
/// largest frame wanted (device px; small for half blocks, which can't use more).
#[derive(Debug, Clone, Copy, PartialEq)]
struct StreamSize {
    viewport: (u32, u32),
    dpr: f64,
    max_frame: (u32, u32),
    /// JPEG frames for `KittyStream` (cheap for Chrome to encode); else PNG.
    jpeg: bool,
}

/// Narrowest page layout for the octant view: below this, sites switch to phone layouts.
const OCTANT_MIN_CSS_W: f64 = 640.0;

/// Octants show 2x4 square pixels a cell (cells are about twice as tall as wide), so lay the
/// page out at 2 CSS px a pixel: body text is ~8 pixels tall and stays legible, where a
/// screen-sized layout squeezed into the pane makes it 2. Narrow panes keep a 640 px layout.
fn octant_stream_size(cols: u16, rows: u16, jpeg: bool) -> StreamSize {
    let (pw, ph) = (cols.max(1) as f64 * 2.0, rows.max(1) as f64 * 4.0);
    let css_per_px = (OCTANT_MIN_CSS_W / pw).max(2.0);
    let viewport = ((pw * css_per_px).round() as u32, (ph * css_per_px).round() as u32);
    StreamSize { viewport, dpr: 1.0, max_frame: viewport, jpeg }
}

/// Screencast `target` on its own connection until `stop`; acks every frame.
fn stream(url: String, target: String, size: StreamSize, headless: bool, tx: Sender<Msg>, stop: Arc<AtomicBool>) {
    let run = || -> R<()> {
        let mut c = Cdp::connect(&url)?;
        let r = c.call("Target.attachToTarget", json!({ "targetId": target, "flatten": true }), None)?;
        let sid = r["sessionId"].as_str().ok_or("no session")?.to_string();
        if headless {
            // Session-scoped: the page gets the pane's size only while this view watches it.
            c.call(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": size.viewport.0, "height": size.viewport.1, "deviceScaleFactor": size.dpr, "mobile": false }),
                Some(&sid),
            )?;
        }
        c.call(
            "Page.startScreencast",
            json!({
                "format": if size.jpeg { "jpeg" } else { "png" },
                "quality": 90,
                "maxWidth": size.max_frame.0,
                "maxHeight": size.max_frame.1,
                "everyNthFrame": 1,
            }),
            Some(&sid),
        )?;
        while !stop.load(Ordering::Relaxed) {
            let Some(m) = c.next_message(Duration::from_millis(200))? else { continue };
            match m["method"].as_str() {
                Some("Page.screencastFrame") => {
                    let p = &m["params"];
                    c.send("Page.screencastFrameAck", json!({ "sessionId": p["sessionId"] }), Some(&sid))?;
                    let msg = Msg::Frame {
                        data: p["data"].as_str().unwrap_or_default().to_string(),
                        w: p.pointer("/metadata/deviceWidth").and_then(Value::as_f64).unwrap_or(size.viewport.0 as f64),
                        h: p.pointer("/metadata/deviceHeight").and_then(Value::as_f64).unwrap_or(size.viewport.1 as f64),
                    };
                    if tx.send(msg).is_err() {
                        return Ok(());
                    }
                }
                Some("Target.detachedFromTarget" | "Inspector.detached") => return Err("tab closed".into()),
                _ => {}
            }
        }
        Ok(())
    };
    if let Err(e) = run() {
        let _ = tx.send(Msg::Gone(e.to_string()));
    }
}

/// Dev benchmark: screencast `url` at a pane-like size while dragging across the page
/// (rotates a 3D view, else selects), and run each frame through `KittyStream`.
pub fn bench_stream(cfg: &Config, url: &str, viewport: (u32, u32), dpr: f64, secs: u64, format: &str, quality: u32) -> R<()> {
    let ep = chrome::ensure(cfg)?;
    let mut c = Cdp::connect(&ep)?;
    let id = page::create_tab(&mut c, url)?;
    let r = c.call("Target.attachToTarget", json!({ "targetId": id, "flatten": true }), None)?;
    let sid = r["sessionId"].as_str().ok_or("no session")?.to_string();
    c.call(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": viewport.0, "height": viewport.1, "deviceScaleFactor": dpr, "mobile": false }),
        Some(&sid),
    )?;
    std::thread::sleep(Duration::from_secs(4));
    let (mw, mh) = ((viewport.0 as f64 * dpr) as u32, (viewport.1 as f64 * dpr) as u32);
    c.call("Page.startScreencast", json!({ "format": format, "quality": quality, "maxWidth": mw, "maxHeight": mh, "everyNthFrame": 1 }), Some(&sid))?;
    let (cx, cy) = (viewport.0 as f64 * 0.7, viewport.1 as f64 * 0.55);
    c.send(
        "Input.dispatchMouseEvent",
        json!({ "type": "mousePressed", "x": cx, "y": cy, "button": "left", "buttons": 1, "clickCount": 1 }),
        Some(&sid),
    )?;
    let mut ks = render::KittyStream::default();
    let (start, mut last_move, mut step) = (Instant::now(), Instant::now(), 0u32);
    let (mut frames, mut in_bytes, mut out_bytes, mut work, mut max_out) = (0u32, 0usize, 0usize, Duration::ZERO, 0usize);
    while start.elapsed() < Duration::from_secs(secs) {
        if last_move.elapsed() >= Duration::from_millis(16) {
            last_move = Instant::now();
            step += 1;
            let x = cx + ((step as f64) / 20.0).sin() * 200.0;
            c.send("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": cy, "button": "left", "buttons": 1 }), Some(&sid))?;
        }
        let Some(m) = c.next_message(Duration::from_millis(5))? else { continue };
        if m["method"] != "Page.screencastFrame" {
            continue;
        }
        let p = &m["params"];
        c.send("Page.screencastFrameAck", json!({ "sessionId": p["sessionId"] }), Some(&sid))?;
        let data = p["data"].as_str().unwrap_or_default();
        let t = Instant::now();
        let mut out = Vec::new();
        ks.draw(&mut out, data, 100, 60, frames == 0)?;
        work += t.elapsed();
        frames += 1;
        in_bytes += data.len();
        out_bytes += out.len();
        max_out = max_out.max(out.len());
    }
    c.send(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseReleased", "x": cx, "y": cy, "button": "left", "buttons": 0, "clickCount": 1 }),
        Some(&sid),
    )?;
    let _ = c.call("Target.closeTarget", json!({ "targetId": id }), None);
    let s = start.elapsed().as_secs_f64();
    let n = frames.max(1) as f64;
    println!(
        "{format} q{quality} {mw}x{mh}: {frames} frames in {s:.1}s = {:.1} fps from Chrome | in {:.0} KB/frame | encode {:.1} ms/frame | out {:.0} KB/frame (max {:.0} KB) = {:.1} MB/s to the terminal",
        n / s,
        in_bytes as f64 / n / 1024.0,
        work.as_secs_f64() * 1000.0 / n,
        out_bytes as f64 / n / 1024.0,
        max_out as f64 / 1024.0,
        out_bytes as f64 / s / 1e6
    );
    Ok(())
}

/// Address-bar editing. Starts with the whole URL selected, like a browser:
/// typing replaces the selection, an arrow key or click drops it; shift+arrows,
/// drag, double-click (word) and triple-click (all) select.
#[derive(Debug, Clone, PartialEq)]
pub struct UrlEdit {
    buf: Vec<char>,
    cur: usize,
    /// Selection runs from here to `cur`.
    anchor: Option<usize>,
}

/// URL separators: word boundaries for double-click and ctrl+w.
const URL_SEPS: &str = "/ .?&=#:";

#[derive(Debug, PartialEq)]
pub enum Edit {
    Editing,
    Go(String),
    Cancel,
}

impl UrlEdit {
    pub fn new(url: &str) -> UrlEdit {
        let buf: Vec<char> = url.chars().collect();
        UrlEdit { cur: buf.len(), anchor: (!buf.is_empty()).then_some(0), buf }
    }

    fn selection(&self) -> Option<std::ops::Range<usize>> {
        let a = self.anchor.filter(|&a| a != self.cur)?;
        Some(a.min(self.cur)..a.max(self.cur))
    }

    /// Delete the selection, if any; true when something was selected.
    fn take_selection(&mut self) -> bool {
        let sel = self.selection();
        self.anchor = None;
        let Some(r) = sel else { return false };
        self.cur = r.start;
        self.buf.drain(r);
        true
    }

    /// Move the cursor; shift extends the selection, otherwise it's dropped.
    fn move_to(&mut self, to: usize, shift: bool) {
        self.anchor = if shift { self.anchor.or(Some(self.cur)) } else { None };
        self.cur = to.min(self.buf.len());
    }

    pub fn key(&mut self, k: KeyEvent) -> Edit {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            KeyCode::Esc => return Edit::Cancel,
            KeyCode::Enter => return Edit::Go(self.text()),
            KeyCode::Char('a') if ctrl => self.move_to(0, false),
            KeyCode::Char('e') if ctrl => self.move_to(self.buf.len(), false),
            KeyCode::Char('u') if ctrl => {
                if !self.take_selection() {
                    self.buf.drain(..self.cur);
                    self.cur = 0;
                }
            }
            KeyCode::Char('w') if ctrl => {
                if !self.take_selection() {
                    let end = self.cur;
                    while self.cur > 0 && self.buf[self.cur - 1] == ' ' {
                        self.cur -= 1;
                    }
                    while self.cur > 0 && !URL_SEPS.contains(self.buf[self.cur - 1]) {
                        self.cur -= 1;
                    }
                    self.buf.drain(self.cur..end);
                }
            }
            KeyCode::Char(c) if !ctrl => {
                self.take_selection();
                self.buf.insert(self.cur, c);
                self.cur += 1;
            }
            KeyCode::Backspace => {
                if !self.take_selection() && self.cur > 0 {
                    self.cur -= 1;
                    self.buf.remove(self.cur);
                }
            }
            KeyCode::Delete => {
                if !self.take_selection() && self.cur < self.buf.len() {
                    self.buf.remove(self.cur);
                }
            }
            KeyCode::Left => self.move_to(self.cur.saturating_sub(1), shift),
            KeyCode::Right => self.move_to(self.cur + 1, shift),
            KeyCode::Home => self.move_to(0, shift),
            KeyCode::End => self.move_to(self.buf.len(), shift),
            _ => {}
        }
        Edit::Editing
    }

    pub fn text(&self) -> String {
        self.buf.iter().collect()
    }

    /// First visible char so the cursor stays inside a `width`-wide field.
    fn scroll(&self, width: usize) -> usize {
        (self.cur + 1).saturating_sub(width.max(1))
    }

    /// Click at field column `col`: 1 places the cursor, 2 selects the word, 3 everything.
    pub fn click(&mut self, col: usize, width: usize, clicks: u8) {
        let at = (self.scroll(width) + col).min(self.buf.len());
        match clicks {
            1 => self.move_to(at, false),
            2 => {
                let sep = |i: usize| URL_SEPS.contains(self.buf[i]);
                let (mut a, mut b) = (at, at);
                if at < self.buf.len() && sep(at) {
                    b += 1; // on a separator: just that character
                } else {
                    while a > 0 && !sep(a - 1) {
                        a -= 1;
                    }
                    while b < self.buf.len() && !sep(b) {
                        b += 1;
                    }
                }
                (self.anchor, self.cur) = (Some(a), b);
            }
            _ => (self.anchor, self.cur) = (Some(0), self.buf.len()),
        }
    }

    /// Drag to field column `col`, extending the selection from where it started.
    pub fn drag(&mut self, col: usize, width: usize) {
        let at = self.scroll(width) + col;
        self.move_to(at, true);
    }
}

/// Output for the writer thread. Frames are large (hundreds of KB), so writing them
/// on the main loop would make keys, clicks and scrolling wait behind every frame.
enum Out {
    Bytes(Vec<u8>),
    /// `raw`: draw with `KittyStream` (only the changed box); `full`: a whole frame, the screen was cleared.
    Frame {
        pre: Vec<u8>,
        b64: String,
        cols: u16,
        img_cols: u16,
        rows: u16,
        renderer: Renderer,
        raw: bool,
        full: bool,
    },
}

/// Write output in order, but when frames pile up show only the newest. Owns the Kitty
/// double-buffer flip so a dropped frame can't make the next one replace the visible image.
fn spawn_writer() -> (Sender<Out>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<Out>();
    let (bytes_tx, bytes_rx) = mpsc::sync_channel::<Vec<u8>>(1);
    let writer = std::thread::spawn(move || {
        let mut so = stdout().lock();
        for buf in bytes_rx {
            if so.write_all(&buf).and_then(|_| so.flush()).is_err() {
                return;
            }
        }
    });
    let handle = std::thread::spawn(move || {
        let _writer = JoinOnDrop(Some(writer));
        let mut flip = false;
        let mut raw_frames = render::KittyStream::default();
        // Dev: `touch <state dir>/perf` to log the frame pipeline once a second to perf.log.
        let perf_on = state::state_dir().join("perf").exists();
        let (mut p_t, mut p_frames, mut p_drawn, mut p_bytes, mut p_enc, mut p_write) =
            (Instant::now(), 0u32, 0u32, 0usize, Duration::ZERO, Duration::ZERO);
        while let Ok(first) = rx.recv() {
            let mut batch = vec![first];
            batch.extend(rx.try_iter());
            let newest = batch.iter().rposition(|o| matches!(o, Out::Frame { .. }));
            // A skipped frame may have been the whole one the screen needed after a clear.
            let any_full = batch.iter().any(|o| matches!(o, Out::Frame { full: true, .. }));
            let mut buf = Vec::new();
            for (i, item) in batch.into_iter().enumerate() {
                match item {
                    Out::Bytes(b) => buf.extend_from_slice(&b),
                    Out::Frame { pre, b64, cols, img_cols, rows, renderer, raw, full } if Some(i) == newest => {
                        p_frames += 1;
                        p_drawn += 1;
                        let t_enc = Instant::now();
                        buf.extend_from_slice(SYNC_ON.as_bytes());
                        buf.extend_from_slice(&pre);
                        let drawn = match renderer {
                            Renderer::Kitty if raw => raw_frames.draw(&mut buf, &b64, img_cols, rows, full || any_full),
                            Renderer::Kitty => {
                                let (id, old) = if flip { (IMAGE_ID + 1, IMAGE_ID) } else { (IMAGE_ID, IMAGE_ID + 1) };
                                flip = !flip;
                                render::kitty_swap(&mut buf, &b64, id, old, img_cols, rows)
                            }
                            Renderer::Blocks => render::blocks(&mut buf, &b64, PAGE_TOP, cols, rows),
                            Renderer::Octants => render::octants(&mut buf, &b64, PAGE_TOP, cols, rows),
                        };
                        if drawn.is_err() {
                            buf.extend_from_slice(b"\x1b[0m");
                        }
                        buf.extend_from_slice(SYNC_OFF.as_bytes());
                        p_enc += t_enc.elapsed();
                    }
                    Out::Frame { .. } => p_frames += 1, // superseded by a newer frame
                }
            }
            // Hand the bytes to the writer and go back for the next frame: making a frame and
            // writing the last one overlap. A full slot (writer still busy) makes this wait,
            // and the frames that pile up meanwhile are batched above, so only the newest is made.
            let t_write = Instant::now();
            p_bytes += buf.len();
            if bytes_tx.send(buf).is_err() {
                return;
            }
            p_write += t_write.elapsed();
            if perf_on && p_t.elapsed() >= Duration::from_secs(1) {
                let s = p_t.elapsed().as_secs_f64();
                let line = format!(
                    "{:.0} frames/s in, {:.0} drawn/s, {:.1} MB/s out, encode {:.0}%, waiting on the writer {:.0}% of the time\n",
                    p_frames as f64 / s,
                    p_drawn as f64 / s,
                    p_bytes as f64 / s / 1e6,
                    p_enc.as_secs_f64() / s * 100.0,
                    p_write.as_secs_f64() / s * 100.0
                );
                use std::io::Write as _;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(state::state_dir().join("perf.log")) {
                    let _ = f.write_all(line.as_bytes());
                }
                (p_t, p_frames, p_drawn, p_bytes, p_enc, p_write) = (Instant::now(), 0, 0, 0, Duration::ZERO, Duration::ZERO);
            }
        }
    });
    (tx, handle)
}

/// Joins the writer when the encoder ends (after dropping its sender), so every byte is out
/// before the terminal is restored.
struct JoinOnDrop(Option<std::thread::JoinHandle<()>>);

impl Drop for JoinOnDrop {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            let _ = h.join();
        }
    }
}

struct Term;

/// Mouse reports in pixels (mode 1016). herdr desktop (libghostty) supports it, in device
/// pixels like its `CSI 14 t` answer; elsewhere a terminal that ignores the mode would send
/// cells that we'd read as pixels, so it stays off.
fn pixel_mouse() -> bool {
    std::env::var_os("HC_TERMINAL_ID").is_some() && std::env::var_os("HERDR_WEB_BROWSER_CELL_MOUSE").is_none()
}

impl Term {
    fn enter() -> R<Term> {
        terminal::enable_raw_mode()?;
        execute!(stdout(), terminal::EnterAlternateScreen, cursor::Hide, event::EnableMouseCapture)?;
        if pixel_mouse() {
            // SGR-Pixels: the same reports, in pixels instead of cells.
            write!(stdout(), "\x1b[?1016h")?;
            stdout().flush()?;
        }
        Ok(Term)
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let mut out = stdout();
        render::kitty_clear(&mut out);
        for id in chrome_ids() {
            let _ = write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
        }
        let _ = write!(out, "\x1b[?1016l");
        let _ = execute!(out, event::DisableMouseCapture, cursor::Show, terminal::LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

/// Chrome colors. On herdr desktop they come from its live theme (synced by the
/// `herdr-web-browser-theme` mod), so the view matches the panes around it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Palette {
    bar: Rgb,
    hover: Rgb,
    fg: Rgb,
    muted: Rgb,
    dim: Rgb,
    field: Rgb,
    field_fg: Rgb,
    selection: Rgb,
    ok: Rgb,
    err: Rgb,
}

impl Palette {
    /// herdr desktop's default dark look, for terminals without a synced theme.
    const DEFAULT: Palette = Palette {
        bar: (33, 37, 43),
        hover: (53, 57, 62),
        fg: (238, 238, 239),
        muted: (156, 158, 161),
        dim: (111, 113, 117),
        field: (52, 56, 61),
        field_fg: (238, 238, 239),
        selection: (50, 56, 68),
        ok: (97, 175, 239),
        err: (224, 108, 117),
    };

    fn from_theme(t: &Value) -> Palette {
        let d = Palette::DEFAULT;
        // The terminal's own background, so the bars blend into the pane's padding
        // instead of showing as darker strips; the field and hover sit slightly raised.
        let bar = color(t, "background", (0, 0, 0)).unwrap_or(d.bar);
        let field = color(t, "selected", bar).unwrap_or(d.field);
        Palette {
            bar,
            hover: color(t, "raised", bar).unwrap_or(d.hover),
            fg: color(t, "foreground", bar).unwrap_or(d.fg),
            muted: color(t, "muted", bar).unwrap_or(d.muted),
            dim: color(t, "dim", bar).unwrap_or(d.dim),
            field,
            field_fg: color(t, "foreground", field).unwrap_or(d.field_fg),
            selection: color(t, "selection", field).unwrap_or(d.selection),
            ok: color(t, "done", bar).unwrap_or(d.ok),
            err: color(t, "blocked", bar).unwrap_or(d.err),
        }
    }
}

/// `#rrggbb`, or `#rrggbbaa` blended over `base` (herdr's hover/border are translucent).
fn parse_hex(s: &str, base: Rgb) -> Option<Rgb> {
    let h = s.strip_prefix('#')?;
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    let (r, g, b) = (byte(0)?, byte(2)?, byte(4)?);
    let a = if h.len() == 8 { byte(6)? as f32 / 255.0 } else { 1.0 };
    let mix = |c: u8, b: u8| (c as f32 * a + b as f32 * (1.0 - a)).round() as u8;
    Some((mix(r, base.0), mix(g, base.1), mix(b, base.2)))
}

fn color(t: &Value, key: &str, base: Rgb) -> Option<Rgb> {
    parse_hex(t[key].as_str()?, base)
}

const ICON_BASE: u32 = 6000;
const ICON_HOVER_BASE: u32 = 6100;
const PILL_BASE: u32 = 6200;
const CAP_LEFT: u32 = 6300;
const CAP_RIGHT: u32 = 6301;

fn icon_index(icon: Icon) -> u32 {
    icons::ALL.iter().position(|x| *x == icon).unwrap_or(0) as u32
}

fn icon_id(icon: Icon, hovered: bool) -> u32 {
    if hovered { ICON_HOVER_BASE + icon_index(icon) } else { ICON_BASE + icon_index(icon) }
}

/// Every chrome image id, for deleting placements and cleanup.
fn chrome_ids() -> Vec<u32> {
    let mut ids: Vec<u32> = icons::ALL.iter().flat_map(|i| [icon_id(*i, false), icon_id(*i, true), PILL_BASE + icon_index(*i)]).collect();
    ids.extend([CAP_LEFT, CAP_RIGHT]);
    ids
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    Back,
    Forward,
    Reload,
    Field,
    TabPrev,
    TabNext,
    SendPage,
    SendSelection,
    Annotate,
    Screenshot,
    Mode,
    Settings,
    Quit,
}

#[derive(Debug, Clone, Copy)]
struct Hit {
    row: u16,
    x0: u16,
    x1: u16,
    act: Act,
}

/// A chrome image slot: (col, row, image id, width in text columns).
type Slot = (u16, u16, u32, u16);

/// One chrome row being painted, with its clickable spans and icon slots.
struct Line {
    buf: Vec<u8>,
    row: u16,
    col: u16,
    hover: Option<(u16, u16)>,
    hits: Vec<Hit>,
    pal: Palette,
    /// Draw icons as Kitty images (else glyphs).
    images: bool,
    /// (col, row, icon, hovered) for each image slot.
    icons: Vec<Slot>,
}

impl Line {
    fn new(row: u16, hover: Option<(u16, u16)>, pal: Palette, images: bool) -> Line {
        let mut buf = Vec::new();
        let _ = queue!(buf, cursor::MoveTo(0, row));
        Line { buf, row, col: 0, hover, hits: Vec::new(), pal, images, icons: Vec::new() }
    }

    fn text(&mut self, s: &str, fg: Rgb, bg: Rgb) {
        let _ = write!(self.buf, "\x1b[38;2;{};{};{}m\x1b[48;2;{};{};{}m{s}", fg.0, fg.1, fg.2, bg.0, bg.1, bg.2);
        self.col += s.chars().count() as u16;
    }

    fn hovered(&self, x0: u16, x1: u16) -> bool {
        self.hover.is_some_and(|(c, r)| r == self.row && (x0..x1).contains(&c))
    }

    /// A borderless herdr-style icon button (4 columns) with a hover highlight;
    /// its name shows in the address bar while hovered.
    fn button(&mut self, icon: Icon, act: Act) {
        let x0 = self.col;
        let hot = self.hovered(x0, x0 + 4);
        if self.images {
            // Hovered: one rounded pill image over all 4 cells; else the bare icon.
            if hot {
                self.icons.push((x0, self.row, PILL_BASE + icon_index(icon), 4));
            } else {
                self.icons.push((x0 + 1, self.row, icon_id(icon, false), 2));
            }
            self.text("    ", self.pal.fg, self.pal.bar);
            self.hits.push(Hit { row: self.row, x0, x1: self.col, act });
            return;
        }
        let (fg, bg) = if hot { (self.pal.fg, self.pal.hover) } else { (self.pal.muted, self.pal.bar) };
        self.text(" ", fg, bg);
        {
            self.text(&format!("{} ", icon.glyph()), fg, bg);
        }
        self.text(" ", fg, bg);
        self.hits.push(Hit { row: self.row, x0, x1: self.col, act });
    }

    fn gap(&mut self) {
        self.text(" ", self.pal.fg, self.pal.bar);
    }

    fn fill(&mut self, to: u16) {
        if to > self.col {
            self.text(&" ".repeat((to - self.col) as usize), self.pal.fg, self.pal.bar);
        }
    }

    fn finish(mut self) -> (Vec<u8>, Vec<Hit>, Vec<Slot>) {
        self.buf.extend_from_slice(b"\x1b[0m");
        (self.buf, self.hits, self.icons)
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// A running screencast; stopping joins it so its session's emulation can't
/// clear the next stream's (Chrome resets overrides when a session detaches).
struct Stream {
    target: String,
    size: StreamSize,
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Stream {
    fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.thread.join();
    }
}

/// Header: a gap, back/forward/reload (4 columns each), a gap, then the address field.
const FIELD_START: u16 = 14;
/// First row of the page: the address bar, then an empty row so the site doesn't butt
/// against it (herdr places images on whole rows and ignores Kitty's pixel offsets).
const PAGE_TOP: u16 = 2;

struct View {
    cfg: Config,
    cells: Cells,
    renderer: Renderer,
    /// Frames as raw RGBA with only the changed box resent (render::KittyStream).
    /// ponytail: herdr desktop only, the one terminal where Kitty frame edits are verified;
    /// probe with `a=q` before enabling it for kitty/Ghostty/WezTerm.
    raw_frames: bool,
    /// Mouse reports arrive in device pixels, not cells: see `pixel_mouse`.
    pixel_mouse: bool,
    owner: Option<String>,
    /// Tab shown when there is no owner.
    tab: Option<String>,
    page: Option<page::Page>,
    streaming: Option<Stream>,
    tx: Sender<Msg>,
    out: Sender<Out>,
    frame: Option<(f64, f64, u16, u16)>,
    /// Last frame received, redrawn after the screen is cleared.
    last_frame: Option<(String, f64, f64)>,
    /// Pane size the screen was last laid out for.
    laid_out: (u16, u16),
    /// Which of the two Kitty image ids holds the frame on screen.
    pal: Palette,
    /// Icons uploaded as Kitty images for the current palette.
    icons_ready: bool,
    /// Modification time of the synced theme file in use.
    theme_at: Option<std::time::SystemTime>,
    /// Chrome bytes as last written; redraw only on change.
    drawn: Vec<u8>,
    hits: Vec<Hit>,
    hover: Option<(u16, u16)>,
    /// Wheel events gathered from one input batch: (x, y, deltaY).
    /// Scrolling still to hand to the page, a little each frame, so a wheel notch glides
    /// (and zooms in 3D apps) instead of jumping.
    wheel: Option<Wheel>,
    /// Mouse buttons held on the page, as CDP's bit mask (left 1, right 2, middle 4).
    held: u8,
    /// The latest pointer move not yet sent (x, y, buttons): a fast drag becomes one move
    /// per batch of input instead of a queue of them.
    pending_move: Option<(f64, f64, u8, &'static str, u8)>,
    url: String,
    title: String,
    tabs: (usize, usize),
    mode: Mode,
    message: String,
    message_at: Instant,
    url_input: Option<UrlEdit>,
    /// When, where, and the click count (1-3) of the last left press.
    last_click: (Instant, u16, u16, u8),
    /// A running annotation: tells it to send early.
    annotating: Option<Sender<crate::annotate::Ctl>>,
}

/// Page pixels one wheel notch (one terminal scroll report) scrolls, like Chrome's own 100.
const WHEEL_NOTCH: f64 = 100.0;
/// How often pending scroll is handed on: about 60 a second.
const WHEEL_FRAME: Duration = Duration::from_millis(16);

struct Wheel {
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
    mods: u8,
    last: Instant,
}

fn button_bit(b: MouseButton) -> u8 {
    match b {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
    }
}

fn button_name(b: MouseButton) -> &'static str {
    match b {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    }
}

/// CDP's modifier bits: Alt 1, Ctrl 2, Meta 4, Shift 8.
fn cdp_modifiers(m: KeyModifiers) -> u8 {
    u8::from(m.contains(KeyModifiers::ALT))
        | u8::from(m.contains(KeyModifiers::CONTROL)) << 1
        | u8::from(m.contains(KeyModifiers::SUPER) || m.contains(KeyModifiers::META)) << 2
        | u8::from(m.contains(KeyModifiers::SHIFT)) << 3
}

impl View {
    fn size() -> (u16, u16) {
        terminal::size().unwrap_or((80, 24))
    }

    fn area() -> (u16, u16) {
        let (c, r) = Self::size();
        // herdr desktop pads terminals on the left only (~14px); the right gets just the
        // leftover sliver. Leaving the last column empty roughly balances the page.
        // ponytail: ±4px of balance, exact centering needs the pane's pixel width.
        let inset = u16::from(std::env::var_os("HC_TERMINAL_ID").is_some());
        (c.saturating_sub(inset).max(1), r.saturating_sub(PAGE_TOP).max(1))
    }

    fn say(&mut self, msg: impl Into<String>) {
        self.message = msg.into();
        self.message_at = Instant::now();
    }

    /// (Re)attach to the tab this view shows: the owner's tab, else the chosen or focused one.
    fn attach(&mut self) -> R<()> {
        let tab_n = match (&self.owner, &self.tab) {
            (None, Some(id)) => {
                let mut c = Cdp::connect(&chrome::ensure(&self.cfg)?)?;
                page::page_targets(&mut c)?.iter().position(|t| &t.id == id).map(|i| i + 1)
            }
            _ => None,
        };
        let mut p = page::resolve(&self.cfg, tab_n, self.owner.is_some())?;
        // Cosmetic: a page that refuses it still shows.
        drop(p.no_overscroll());
        self.tab = Some(p.tab.id.clone());
        self.page = Some(p);
        Ok(())
    }

    fn stream_size(&self) -> StreamSize {
        let (c, r) = Self::area();
        if self.renderer == Renderer::Octants {
            return octant_stream_size(c, r, self.raw_frames);
        }
        let viewport = ((c as f64 * self.cells.w / self.cells.dpr) as u32, (r as f64 * self.cells.h / self.cells.dpr) as u32);
        // The page still lays out at the pane's CSS size; only the frames get fewer pixels.
        let dpr = self.cfg.view_resolution.map_or(self.cells.dpr, |v| v.clamp(0.5, self.cells.dpr.max(0.5)));
        let max_frame = match self.renderer {
            Renderer::Kitty => ((viewport.0 as f64 * dpr) as u32, (viewport.1 as f64 * dpr) as u32),
            // Two pixels per cell; 4x that leaves room for box-averaging.
            _ => (c as u32 * 4, r as u32 * 8),
        };
        StreamSize { viewport, dpr, max_frame, jpeg: self.raw_frames }
    }

    fn ensure_stream(&mut self) -> R<()> {
        if self.page.is_none() {
            self.attach()?;
        }
        let target = self.page.as_ref().map(|p| p.tab.id.clone()).unwrap_or_default();
        let size = self.stream_size();
        if let Some(st) = &self.streaming
            && st.target == target
            && st.size == size
        {
            return Ok(());
        }
        if let Some(st) = self.streaming.take() {
            st.stop();
        }
        let headless = state::load()?.mode == Some(Mode::Headless);
        // Hidden (background) tabs don't paint, so no frames. Headed, activating also
        // raises Chrome's window over herdr on every reattach, so leave it be there.
        if headless && let Some(p) = self.page.as_mut() {
            let _ = p.activate();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (url, tx, s2, t2) = (chrome::ensure(&self.cfg)?, self.tx.clone(), stop.clone(), target.clone());
        let thread = std::thread::spawn(move || stream(url, t2, size, headless, tx, s2));
        self.streaming = Some(Stream { target, size, stop, thread });
        Ok(())
    }

    fn reset(&mut self) {
        if let Some(st) = self.streaming.take() {
            st.stop();
        }
        self.page = None;
    }

    /// The owner's mapping can change underneath us (`herdr-web-browser tab n`).
    fn owner_moved(&self) -> bool {
        let (Some(o), Some(p)) = (&self.owner, &self.page) else { return false };
        state::load().ok().and_then(|s| s.tabs.get(o).cloned()).is_some_and(|id| id != p.tab.id)
    }

    fn refresh_header(&mut self) {
        let Some(p) = self.page.as_mut() else { return };
        let info = p.info().unwrap_or(Value::Null);
        let tabs = page::page_targets(&mut p.cdp).unwrap_or_default();
        self.tabs = (tabs.iter().position(|t| t.id == p.tab.id).map_or(0, |i| i + 1), tabs.len());
        self.mode = state::load().ok().and_then(|s| s.mode).unwrap_or_default();
        self.url = info["url"].as_str().unwrap_or("").to_string();
        let title = info["title"].as_str().unwrap_or("").to_string();
        if title != self.title {
            // The pane header (herdr desktop and TUI) shows the terminal title.
            let clean: String = title.chars().filter(|c| !c.is_control()).take(80).collect();
            let name = if clean.is_empty() { "Browser".to_string() } else { format!("Browser · {clean}") };
            self.write(format!("\x1b]2;{name}\x07").into_bytes());
        }
        self.title = title;
    }

    /// Right of the address bar: only the non-obvious state, Chrome popped out into a window.
    fn tag(&self) -> &'static str {
        if self.mode == Mode::Headed { " window " } else { "" }
    }

    fn images(&self) -> bool {
        self.renderer == Renderer::Kitty && self.icons_ready
    }

    /// Address field: (first inner column, inner width).
    fn field(&self) -> (u16, usize) {
        let cols = Self::size().0 as usize;
        let tag = self.tag().chars().count();
        // Caps (2), gap, tag, annotate + screenshot + window + settings buttons (16), trailing gap.
        (FIELD_START + 1, cols.saturating_sub(FIELD_START as usize + tag + 20).max(1))
    }

    fn header(&self) -> (Vec<u8>, Vec<Hit>, Vec<Slot>) {
        let cols = Self::size().0;
        let p = self.pal;
        let mut l = Line::new(0, self.hover, p, self.images());
        l.gap();
        l.button(Icon::Back, Act::Back);
        l.button(Icon::Forward, Act::Forward);
        l.button(Icon::Reload, Act::Reload);
        l.gap();
        let (start, width) = self.field();
        let x0 = l.col;
        let rounded = l.images;
        if rounded {
            l.icons.push((l.col, 0, CAP_LEFT, 1));
            l.text(" ", p.field_fg, p.bar);
        } else {
            l.text(" ", p.field_fg, p.field);
        }
        match &self.url_input {
            Some(e) => {
                let first = e.scroll(width);
                for i in 0..width {
                    let idx = first + i;
                    let ch = e.buf.get(idx).copied().unwrap_or(' ');
                    let (fg, bg) = if idx == e.cur {
                        (p.field, p.field_fg) // block cursor
                    } else if e.selection().is_some_and(|r| r.contains(&idx)) {
                        (p.field_fg, p.selection)
                    } else {
                        (p.field_fg, p.field)
                    };
                    l.text(&ch.to_string(), fg, bg);
                }
            }
            None => {
                let (text, fg) = self.field_text(start, width);
                let shown = clip(&text, width);
                let pad = width - shown.chars().count();
                l.text(&format!("{shown}{}", " ".repeat(pad)), fg, p.field);
            }
        }
        if rounded {
            l.icons.push((l.col, 0, CAP_RIGHT, 1));
            l.text(" ", p.field_fg, p.bar);
        } else {
            l.text(" ", p.field_fg, p.field);
        }
        l.hits.push(Hit { row: 0, x0, x1: l.col, act: Act::Field });
        l.gap();
        l.text(self.tag(), p.dim, p.bar);
        // Send screenshot, plus the window button: the only way to pop Chrome out.
        // Tabs, page/selection sends and quit stay on their ctrl+ keys.
        l.button(Icon::Annotate, Act::Annotate);
        l.button(Icon::Camera, Act::Screenshot);
        l.button(Icon::Window, Act::Mode);
        l.button(Icon::Settings, Act::Settings);
        l.fill(cols);
        l.finish()
    }

    /// The idle address field doubles as the status line: a hovered button's name,
    /// else the latest message for a few seconds, else the URL.
    fn field_text(&self, start: u16, width: usize) -> (String, Rgb) {
        let p = self.pal;
        let hovered = self.hover.and_then(|(c, r)| self.hits.iter().find(|h| h.row == r && (h.x0..h.x1).contains(&c)));
        if let Some(h) = hovered.filter(|h| h.act != Act::Field) {
            return (self.describe(h.act).to_string(), p.fg);
        }
        if !self.message.is_empty() && self.message_at.elapsed() < Duration::from_secs(6) {
            let bad = self.message.starts_with("error") || self.message.starts_with("view lost");
            return (self.message.clone(), if bad { p.err } else { p.ok });
        }
        (self.url.clone(), if self.hovered_field(start, width) { p.fg } else { p.muted })
    }

    fn hovered_field(&self, start: u16, width: usize) -> bool {
        self.hover.is_some_and(|(c, r)| r == 0 && c >= start && ((c - start) as usize) < width)
    }

    /// What a control does, shown while it's hovered.
    fn describe(&self, act: Act) -> &'static str {
        match act {
            Act::Back => "Back",
            Act::Forward => "Forward",
            Act::Reload => "Reload",
            Act::Field => "Edit address",
            Act::TabPrev => "Previous tab",
            Act::TabNext => "Next tab",
            Act::SendPage => "Send page to agent",
            Act::SendSelection => "Send selection to agent",
            Act::Annotate if self.annotating.is_some() => "Send annotations to agent (Esc in the page cancels)",
            Act::Annotate => "Annotate: click elements, write notes, send them to the agent",
            Act::Screenshot => "Send screenshot to agent",
            Act::Mode if self.mode == Mode::Headed => "Run headless",
            Act::Mode => "Open in a window",
            Act::Settings => "Settings: set up agents, import Chrome sign-ins",
            Act::Quit => "Close view",
        }
    }

    /// Upload every icon, plain and hovered, once per palette.
    fn upload_icons(&mut self) -> R<()> {
        if self.renderer != Renderer::Kitty {
            return Ok(());
        }
        use base64::Engine;
        let (w, h) = ((2.0 * self.cells.w * 2.0).round() as u32, (self.cells.h * 2.0).round() as u32);
        let mut out = Vec::new();
        let b64 = |png: Vec<u8>| base64::engine::general_purpose::STANDARD.encode(png);
        let cell_w = (self.cells.w * 2.0).round() as u32;
        for icon in icons::ALL {
            for hot in [false, true] {
                let png = icon.png(if hot { self.pal.fg } else { self.pal.muted }, w, h, 0.62)?;
                render::kitty_upload(&mut out, &b64(png), icon_id(icon, hot))?;
            }
            let pill = icons::pill_png(icon, self.pal.fg, self.pal.hover, cell_w * 4, h)?;
            render::kitty_upload(&mut out, &b64(pill), PILL_BASE + icon_index(icon))?;
        }
        render::kitty_upload(&mut out, &b64(icons::cap_png(true, self.pal.field, cell_w, h)?), CAP_LEFT)?;
        render::kitty_upload(&mut out, &b64(icons::cap_png(false, self.pal.field, cell_w, h)?), CAP_RIGHT)?;
        self.write(out);
        self.icons_ready = true;
        self.drawn.clear();
        Ok(())
    }

    fn draw_chrome(&mut self) -> R<()> {
        let (h, hits, slots) = self.header();
        self.hits = hits;
        let mut out = Vec::with_capacity(h.len() + 64 * slots.len() + 16);
        out.extend_from_slice(SYNC_ON.as_bytes());
        out.extend_from_slice(&h);
        if !slots.is_empty() {
            // Re-place every icon: drop old placements (keeping the images), put new ones.
            for id in chrome_ids() {
                write!(out, "\x1b_Ga=d,d=i,i={id},q=2\x1b\\")?;
            }
            for (n, (col, row, id, cols)) in slots.iter().enumerate() {
                queue!(out, cursor::MoveTo(*col, *row))?;
                write!(out, "\x1b_Ga=p,i={id},p={},c={},r=1,C=1,q=2\x1b\\", n + 1, self.cells.img_cols(*cols))?;
            }
        }
        out.extend_from_slice(SYNC_OFF.as_bytes());
        if out == self.drawn {
            return Ok(());
        }
        self.write(out.clone());
        self.drawn = out;
        Ok(())
    }

    /// Pick up a changed herdr desktop theme (light/dark switch, theme change).
    fn reload_theme(&mut self) -> R<()> {
        let path = state::state_dir().join("theme.json");
        let Ok(modified) = std::fs::metadata(&path).and_then(|m| m.modified()) else { return Ok(()) };
        if self.theme_at == Some(modified) {
            return Ok(());
        }
        self.theme_at = Some(modified);
        let t: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        let pal = Palette::from_theme(&t);
        if pal != self.pal || !self.icons_ready {
            self.pal = pal;
            self.upload_icons()?;
        }
        Ok(())
    }

    /// Re-lay everything out when the pane size changed. Panes are often resized right
    /// after they open, sometimes before a Resize event can be read, so poll for it.
    fn relayout_if_resized(&mut self) -> R<()> {
        let size = Self::size();
        if size == self.laid_out {
            return Ok(());
        }
        self.laid_out = size;
        let mut clear = Vec::new();
        render::kitty_clear(&mut clear);
        queue!(clear, terminal::Clear(terminal::ClearType::All))?;
        self.write(clear);
        self.frame = None;
        self.drawn.clear();
        // Clearing the screen frees images nothing shows, icons included: upload them again.
        if self.icons_ready {
            self.upload_icons()?;
        }
        self.draw_chrome()?;
        if let Some((data, w, h)) = self.last_frame.clone() {
            self.draw_frame(&data, w, h)?;
        }
        Ok(())
    }

    fn write(&self, bytes: Vec<u8>) {
        let _ = self.out.send(Out::Bytes(bytes));
    }

    fn draw_frame(&mut self, data: &str, w: f64, h: f64) -> R<()> {
        let (cols, rows) = Self::area();
        let (c, r) = render::fit(w, h, cols, rows, self.cells.aspect());
        let mut pre = Vec::new();
        if self.frame.is_some_and(|(_, _, pc, pr)| (pc, pr) != (c, r)) {
            for row in PAGE_TOP..PAGE_TOP + rows {
                queue!(pre, cursor::MoveTo(0, row), terminal::Clear(terminal::ClearType::CurrentLine))?;
            }
        }
        queue!(pre, cursor::MoveTo(0, PAGE_TOP))?;
        let (raw, full) = (self.raw_frames, self.frame.is_none());
        let frame = Out::Frame { pre, b64: data.to_string(), cols: c, img_cols: self.cells.img_cols(c), rows: r, renderer: self.renderer, raw, full };
        let _ = self.out.send(frame);
        self.frame = Some((w, h, c, r));
        if self.last_frame.as_ref().is_none_or(|(d, _, _)| d != data) {
            self.last_frame = Some((data.to_string(), w, h));
        }
        Ok(())
    }

    /// Terminal cell -> page CSS px, if the cell is on the frame.
    fn to_page(&self, col: u16, row: u16) -> Option<(f64, f64)> {
        let (w, h, c, r) = self.frame?;
        let y = row.checked_sub(PAGE_TOP)?;
        (col < c && y < r).then(|| ((col as f64 + 0.5) / c as f64 * w, (y as f64 + 0.5) / r as f64 * h))
    }

    /// Terminal device pixel -> page CSS px, if it's on the frame. The image spans its
    /// image columns across and its rows down (herdr places images on whole cells).
    fn px_to_page(&self, px: f64, py: f64) -> Option<(f64, f64)> {
        let (w, h, c, r) = self.frame?;
        let fw = self.cells.img_cols(c) as f64 * self.cells.img_w;
        let (fx, fy) = (px / fw, (py - PAGE_TOP as f64 * self.cells.h) / (r as f64 * self.cells.h));
        ((0.0..1.0).contains(&fx) && (0.0..1.0).contains(&fy)).then_some((fx * w, fy * h))
    }

    fn navigate(&mut self, url: &str) {
        if let Some(p) = self.page.as_mut() {
            match p.navigate(url) {
                Ok(_) => self.message.clear(),
                Err(e) => self.say(format!("error: {e}")),
            }
        }
        self.refresh_header();
    }

    fn history(&mut self, delta: i32) {
        if let Some(p) = self.page.as_mut() {
            let r = match delta {
                0 => p.reload(),
                d if d < 0 => p.back(),
                _ => p.forward(),
            };
            if let Err(e) = r {
                self.say(format!("error: {e}"));
            }
        }
        self.refresh_header();
    }

    /// One mouse event to the page: `button` is the one that changed (or is dragging),
    /// `buttons` all held after it, `mods` CDP's modifier bits.
    fn mouse(&mut self, kind: &str, (x, y): (f64, f64), button: &str, buttons: u8, clicks: u8, mods: u8) -> R<()> {
        let Some(p) = self.page.as_mut() else { return Ok(()) };
        let params = json!({ "type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": clicks, "modifiers": mods });
        let sid = p.session.clone();
        if kind == "mouseMoved" {
            // Don't wait for Chrome to handle each move; later calls skip the replies.
            p.cdp.send("Input.dispatchMouseEvent", params, Some(&sid))?;
        } else {
            p.cdp.call("Input.dispatchMouseEvent", params, Some(&sid))?;
        }
        Ok(())
    }

    fn flush_move(&mut self) -> R<()> {
        match self.pending_move.take() {
            Some((x, y, held, button, mods)) => self.mouse("mouseMoved", (x, y), button, held, 0, mods),
            None => Ok(()),
        }
    }

    /// Hand the page its next slice of pending scroll: about a third of what's left each
    /// frame, so a notch plays out over ~150 ms and a flick from a trackpad stays a flick.
    fn wheel_step(&mut self) -> R<()> {
        let Some(w) = self.wheel.as_mut() else { return Ok(()) };
        if w.last.elapsed() < WHEEL_FRAME {
            return Ok(());
        }
        w.last = Instant::now();
        let slice = |left: f64| if left.abs() <= 4.0 { left } else { (left * 0.35).clamp(-400.0, 400.0).round() };
        let (dx, dy) = (slice(w.dx), slice(w.dy));
        w.dx -= dx;
        w.dy -= dy;
        let params = json!({ "type": "mouseWheel", "x": w.x, "y": w.y, "deltaX": dx, "deltaY": dy, "modifiers": w.mods });
        if w.dx == 0.0 && w.dy == 0.0 {
            self.wheel = None;
        }
        let Some(p) = self.page.as_mut() else { return Ok(()) };
        let sid = p.session.clone();
        p.cdp.send("Input.dispatchMouseEvent", params, Some(&sid))?;
        Ok(())
    }

    fn key(&mut self, k: KeyEvent) -> R<()> {
        let Some(p) = self.page.as_mut() else { return Ok(()) };
        let sid = p.session.clone();
        let named = |key: &str, code: &str, vk: u32| json!({ "key": key, "code": code, "windowsVirtualKeyCode": vk });
        let base = match k.code {
            KeyCode::Enter => json!({ "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "text": "\r" }),
            KeyCode::Backspace => named("Backspace", "Backspace", 8),
            KeyCode::Tab => named("Tab", "Tab", 9),
            KeyCode::Esc => named("Escape", "Escape", 27),
            KeyCode::Left => named("ArrowLeft", "ArrowLeft", 37),
            KeyCode::Up => named("ArrowUp", "ArrowUp", 38),
            KeyCode::Right => named("ArrowRight", "ArrowRight", 39),
            KeyCode::Down => named("ArrowDown", "ArrowDown", 40),
            KeyCode::Delete => named("Delete", "Delete", 46),
            KeyCode::Home => named("Home", "Home", 36),
            KeyCode::End => named("End", "End", 35),
            KeyCode::PageUp => named("PageUp", "PageUp", 33),
            KeyCode::PageDown => named("PageDown", "PageDown", 34),
            KeyCode::Char(c) => {
                let s = c.to_string();
                json!({ "key": s, "text": s, "unmodifiedText": s })
            }
            _ => return Ok(()),
        };
        let mut mods = 0;
        if k.modifiers.contains(KeyModifiers::ALT) {
            mods |= 1;
        }
        if k.modifiers.contains(KeyModifiers::SHIFT) {
            mods |= 8;
        }
        for kind in ["keyDown", "keyUp"] {
            let mut ev = base.clone();
            ev["type"] = json!(kind);
            ev["modifiers"] = json!(mods);
            if kind == "keyUp" {
                ev.as_object_mut().map(|o| o.remove("text"));
            }
            p.cdp.call("Input.dispatchKeyEvent", ev, Some(&sid))?;
        }
        Ok(())
    }

    fn switch_tab(&mut self, delta: isize) -> R<()> {
        let mut c = Cdp::connect(&chrome::ensure(&self.cfg)?)?;
        let tabs = page::page_targets(&mut c)?;
        if tabs.is_empty() {
            return Ok(());
        }
        let cur = self.page.as_ref().and_then(|p| tabs.iter().position(|t| t.id == p.tab.id)).unwrap_or(0) as isize;
        let next = tabs[(cur + delta).rem_euclid(tabs.len() as isize) as usize].id.clone();
        match &self.owner {
            Some(o) => state::update(|s| s.tabs.insert(o.clone(), next.clone())).map(drop)?,
            None => self.tab = Some(next),
        }
        self.reset();
        Ok(())
    }

    fn send(&mut self, kind: SendKind) {
        let label = match kind {
            SendKind::Page => "page",
            SendKind::Selection => "selection",
            SendKind::Screenshot => "screenshot",
        };
        self.say(format!("sending {label}…"));
        let _ = self.draw_chrome();
        let agent = self.owner_agent();
        // Without an owner the view may show any tab; send that one.
        let tab = match (&self.owner, &self.tab) {
            (None, Some(id)) => Cdp::connect(&chrome::ensure(&self.cfg).unwrap_or_default())
                .and_then(|mut c| page::page_targets(&mut c))
                .ok()
                .and_then(|tabs| tabs.iter().position(|t| &t.id == id).map(|i| i + 1)),
            _ => None,
        };
        match agent::send_from_browser(kind, tab, agent.as_deref(), &self.cfg) {
            Ok(t) => self.say(format!("✓ sent {label} to {t}")),
            Err(e) => self.say(format!("error: {e}")),
        }
    }

    /// A view opened beside an agent sends to that agent (never to a plain shell).
    fn owner_agent(&self) -> Option<String> {
        let host = crate::host::host();
        self.owner.clone().filter(|o| crate::host::agents(host).is_ok_and(|(list, _)| list.iter().any(|a| &a.id == o || &a.pane_id == o)))
    }

    /// Start annotate mode in the shown tab; pressed again while it runs, send the notes.
    fn annotate(&mut self) {
        if let Some(ctl) = &self.annotating {
            let _ = ctl.send(crate::annotate::Ctl::Send);
            self.say("sending annotations…");
            return;
        }
        let Some(tab) = self.page.as_ref().map(|p| p.tab.id.clone()) else {
            self.say("no page to annotate yet");
            return;
        };
        let (ctl, rx) = mpsc::channel();
        self.annotating = Some(ctl);
        let (cfg, agent, tx) = (self.cfg.clone(), self.owner_agent(), self.tx.clone());
        std::thread::spawn(move || {
            let msg = crate::annotate::run(&cfg, &tab, agent.as_deref(), rx).unwrap_or_else(|e| format!("error: {e}"));
            let _ = tx.send(Msg::Annotated(msg));
        });
        self.say("annotate: click elements and write a note on each; ✎ or ctrl-a sends, Esc cancels");
    }

    /// The settings dialog is a herdr desktop mod; elsewhere, point at the commands.
    fn open_settings(&mut self) {
        let opened = std::env::var_os("HC_TERMINAL_ID").is_some()
            && crate::host::run("herdr-app", &["do", "mod.open", "--name", "herdr-web-browser-settings"]).is_ok();
        if !opened {
            self.say("settings: run `herdr-web-browser install-agents` or `import-logins --list`");
        }
    }

    fn toggle_mode(&mut self) -> R<()> {
        self.say("switching mode…");
        self.draw_chrome()?;
        self.reset();
        let next = match state::load()?.mode.unwrap_or_default() {
            Mode::Headed => Mode::Headless,
            Mode::Headless => Mode::Headed,
        };
        match chrome::switch_mode(next, &self.cfg) {
            Ok(()) => self.say(format!("✓ now {}", if next == Mode::Headless { "headless" } else { "in a window" })),
            Err(e) => self.say(format!("error: {e}")),
        }
        Ok(())
    }

    /// Returns false to quit.
    fn act(&mut self, act: Act, col: u16) -> R<bool> {
        match act {
            Act::Back => self.history(-1),
            Act::Forward => self.history(1),
            Act::Reload => self.history(0),
            Act::Field => {
                let (start, width) = self.field();
                match self.url_input.as_mut() {
                    Some(e) => e.click(col.saturating_sub(start) as usize, width, 1),
                    None => self.url_input = Some(UrlEdit::new(&self.url)),
                }
            }
            Act::TabPrev => self.switch_tab(-1)?,
            Act::TabNext => self.switch_tab(1)?,
            Act::SendPage => self.send(SendKind::Page),
            Act::SendSelection => self.send(SendKind::Selection),
            Act::Annotate => self.annotate(),
            Act::Screenshot => self.send(SendKind::Screenshot),
            Act::Mode => self.toggle_mode()?,
            Act::Settings => self.open_settings(),
            Act::Quit => return Ok(false),
        }
        Ok(true)
    }

    /// Returns false to quit.
    fn on_key(&mut self, k: KeyEvent) -> R<bool> {
        if let Some(edit) = self.url_input.as_mut() {
            match edit.key(k) {
                Edit::Editing => {}
                Edit::Cancel => self.url_input = None,
                Edit::Go(url) => {
                    self.url_input = None;
                    if !url.trim().is_empty() {
                        self.navigate(url.trim());
                    }
                }
            }
            return Ok(true);
        }
        if k.modifiers.contains(KeyModifiers::CONTROL)
            && let KeyCode::Char(c) = k.code
        {
            let act = match c {
                'q' => Act::Quit,
                'l' => Act::Field,
                'r' => Act::Reload,
                'b' => Act::Back,
                'f' => Act::Forward,
                'n' => Act::TabNext,
                'p' => Act::TabPrev,
                'g' => Act::SendPage,
                's' => Act::SendSelection,
                'x' => Act::Screenshot,
                'a' => Act::Annotate,
                'e' => Act::Mode,
                _ => {
                    self.key(k)?;
                    return Ok(true);
                }
            };
            return self.act(act, 0);
        }
        self.key(k)?;
        Ok(true)
    }

    /// Returns false to quit.
    fn on_mouse(&mut self, mut m: event::MouseEvent) -> R<bool> {
        let mut exact = None;
        if self.pixel_mouse {
            let (px, py) = (m.column as f64, m.row as f64);
            (m.column, m.row) = ((px / self.cells.w) as u16, (py / self.cells.h) as u16);
            exact = Some((px, py));
        }
        // The spacer row under the address bar belongs to the chrome too.
        let on_chrome = m.row < PAGE_TOP;
        if matches!(m.kind, MouseEventKind::Moved | MouseEventKind::Drag(_)) {
            self.hover = on_chrome.then_some((m.column, m.row));
        }
        let mut clicks = 1;
        if m.kind == MouseEventKind::Down(MouseButton::Left) {
            let (t, c, r, n) = self.last_click;
            let again = t.elapsed() < Duration::from_millis(400) && (c, r) == (m.column, m.row);
            clicks = if again { n % 3 + 1 } else { 1 };
            self.last_click = (Instant::now(), m.column, m.row, clicks);
        }
        if on_chrome {
            let (start, width) = self.field();
            let col = m.column.saturating_sub(start) as usize;
            if m.kind == MouseEventKind::Drag(MouseButton::Left)
                && m.row == 0
                && let Some(e) = self.url_input.as_mut()
            {
                e.drag(col, width);
            }
            if m.kind == MouseEventKind::Down(MouseButton::Left)
                && let Some(h) = self.hits.iter().find(|h| h.row == m.row && (h.x0..h.x1).contains(&m.column)).copied()
            {
                if let (Act::Field, Some(e)) = (h.act, self.url_input.as_mut()) {
                    e.click(col, width, clicks);
                    return Ok(true);
                }
                return self.act(h.act, m.column);
            }
            return Ok(true);
        }
        if matches!(m.kind, MouseEventKind::Down(_)) {
            self.url_input = None; // clicking the page leaves the address bar
        }
        let at = match exact {
            Some((px, py)) => self.px_to_page(px, py),
            None => self.to_page(m.column, m.row),
        };
        let Some((x, y)) = at else { return Ok(true) };
        let mods = cdp_modifiers(m.modifiers);
        match m.kind {
            MouseEventKind::Drag(b) => {
                self.pending_move = Some((x, y, self.held | button_bit(b), button_name(b), mods));
                return Ok(true);
            }
            // Hover, so the page's :hover styles and the annotate highlight follow the mouse.
            MouseEventKind::Moved => {
                self.pending_move = Some((x, y, 0, "none", mods));
                return Ok(true);
            }
            _ => self.flush_move()?,
        }
        match m.kind {
            MouseEventKind::Down(b) => {
                let n = if b == MouseButton::Left { clicks } else { 1 };
                self.mouse("mouseMoved", (x, y), "none", self.held, 0, mods)?;
                self.held |= button_bit(b);
                self.mouse("mousePressed", (x, y), button_name(b), self.held, n, mods)?;
            }
            MouseEventKind::Up(b) => {
                self.held &= !button_bit(b);
                self.mouse("mouseReleased", (x, y), button_name(b), self.held, 1, mods)?;
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp | MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => {
                let (dx, dy) = match m.kind {
                    MouseEventKind::ScrollDown => (0.0, WHEEL_NOTCH),
                    MouseEventKind::ScrollUp => (0.0, -WHEEL_NOTCH),
                    MouseEventKind::ScrollRight => (WHEEL_NOTCH, 0.0),
                    _ => (-WHEEL_NOTCH, 0.0),
                };
                let w = self.wheel.get_or_insert(Wheel { x, y, dx: 0.0, dy: 0.0, mods, last: Instant::now() - WHEEL_FRAME });
                // Turning the wheel the other way stops what's left, as a real wheel does.
                if w.dy * dy < 0.0 {
                    w.dy = 0.0;
                }
                if w.dx * dx < 0.0 {
                    w.dx = 0.0;
                }
                (w.x, w.y, w.mods) = (x, y, mods);
                w.dx += dx;
                w.dy += dy;
            }
            _ => {}
        }
        Ok(true)
    }
}

pub fn run(cfg: Config) -> R<()> {
    let (tx, rx): (Sender<Msg>, Receiver<Msg>) = mpsc::channel();
    let _term = Term::enter()?;
    let (cells, renderer) = render::detect(&cfg);
    let (out, writer) = spawn_writer();
    let mut v = View {
        cfg,
        cells,
        renderer,
        raw_frames: renderer == Renderer::Kitty && std::env::var_os("HC_TERMINAL_ID").is_some(),
        pixel_mouse: pixel_mouse(),
        // Only an explicit --owner: the view's own terminal isn't an agent worth a tab.
        owner: page::OWNER.get().cloned(),
        tab: None,
        page: None,
        streaming: None,
        tx,
        out,
        frame: None,
        last_frame: None,
        laid_out: (0, 0),
        pal: Palette::DEFAULT,
        icons_ready: false,
        theme_at: None,
        drawn: Vec::new(),
        hits: Vec::new(),
        hover: None,
        wheel: None,
        held: 0,
        pending_move: None,
        url: String::new(),
        title: "starting browser…".into(),
        tabs: (0, 0),
        mode: state::load().ok().and_then(|s| s.mode).unwrap_or_default(),
        message: String::new(),
        message_at: Instant::now(),
        url_input: None,
        last_click: (Instant::now(), u16::MAX, u16::MAX, 0),
        annotating: None,
    };
    if v.renderer == Renderer::Kitty {
        let _ = v.upload_icons();
    }
    let input = v.tx.clone();
    std::thread::spawn(move || {
        while let Ok(e) = event::read() {
            if input.send(Msg::Input(e)).is_err() {
                break;
            }
        }
    });
    let result = event_loop(&mut v, &rx);
    // Let the writer finish before the terminal is restored, so output doesn't interleave.
    drop(v);
    let _ = writer.join();
    result
}

fn event_loop(v: &mut View, rx: &Receiver<Msg>) -> R<()> {
    if std::env::var_os("HC_TERMINAL_ID").is_some() {
        // Ask herdr desktop for its theme; the mod writes theme.json, picked up below.
        std::thread::spawn(|| drop(crate::host::run("herdr-app", &["do", "mod.open", "--name", "herdr-web-browser-theme"])));
    }
    let mut last_tick = Instant::now() - Duration::from_secs(10);
    let mut last_gc = Instant::now();
    loop {
        v.relayout_if_resized()?;
        if last_tick.elapsed() >= Duration::from_secs(1) {
            last_tick = Instant::now();
            if let Err(e) = v.reload_theme() {
                v.say(format!("error: theme: {e}"));
            }
            if v.owner_moved() {
                v.reset();
            }
            match v.ensure_stream() {
                Ok(()) => v.refresh_header(),
                Err(e) => {
                    v.reset();
                    v.say(format!("view lost: {e}; reconnecting"));
                }
            }
            if last_gc.elapsed() >= Duration::from_secs(15) {
                last_gc = Instant::now();
                if let Some(p) = v.page.as_mut() {
                    let _ = page::gc(&mut p.cdp);
                }
            }
            v.draw_chrome()?;
        }
        // Sleep until a frame, input or the next tick: a frame is drawn as soon as it lands.
        if let Err(e) = v.wheel_step() {
            v.say(format!("error: {e}"));
        }
        let mut wait = Duration::from_secs(1).saturating_sub(last_tick.elapsed()).max(Duration::from_millis(1));
        if v.wheel.is_some() {
            wait = wait.min(WHEEL_FRAME);
        }
        let first = match rx.recv_timeout(wait) {
            Ok(m) => m,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        };
        // Take everything already queued: frames collapse to the newest, a fast scroll to
        // one wheel event and a fast drag to one move.
        let (mut latest, mut input) = (None, false);
        for m in std::iter::once(first).chain(std::iter::from_fn(|| rx.try_recv().ok())) {
            let res = match m {
                Msg::Frame { data, w, h } => {
                    latest = Some((data, w, h));
                    Ok(true)
                }
                Msg::Gone(e) => {
                    v.reset();
                    v.say(format!("view lost: {e}; reattaching"));
                    Ok(true)
                }
                Msg::Annotated(m) => {
                    v.annotating = None;
                    v.say(m);
                    Ok(true)
                }
                Msg::Input(ev) => {
                    input = true;
                    match ev {
                        Event::Key(k) if k.kind == KeyEventKind::Press => v.flush_move().and_then(|_| v.on_key(k)),
                        Event::Mouse(m) => v.on_mouse(m),
                        Event::Resize(..) => {
                            // relayout_if_resized repaints; the tick restarts the stream at the new size.
                            last_tick = Instant::now() - Duration::from_secs(10);
                            Ok(true)
                        }
                        _ => Ok(true),
                    }
                }
            };
            match res {
                Ok(false) => return Ok(()),
                Ok(true) => {}
                Err(e) => {
                    v.say(format!("error: {e}"));
                    v.reset();
                }
            }
        }
        if let Err(e) = v.flush_move() {
            v.say(format!("error: {e}"));
        }
        if let Err(e) = v.wheel_step() {
            v.say(format!("error: {e}"));
        }
        if let Some((data, w, h)) = latest
            && let Err(e) = v.draw_frame(&data, w, h)
        {
            v.say(format!("error: {e}"));
        }
        if !input {
            continue;
        }
        v.draw_chrome()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn typing_replaces_the_selected_url() {
        let mut e = UrlEdit::new("https://example.com/");
        e.key(k(KeyCode::Char('x')));
        assert_eq!(e.key(k(KeyCode::Enter)), Edit::Go("x".into()));
    }

    #[test]
    fn arrows_drop_the_selection_and_edit_in_place() {
        let mut e = UrlEdit::new("https://a.com/");
        e.key(k(KeyCode::Left));
        e.key(k(KeyCode::Backspace));
        e.key(k(KeyCode::Char('x')));
        assert_eq!(e.text(), "https://a.cox/");
    }

    #[test]
    fn double_click_selects_the_word_under_it() {
        let mut e = UrlEdit::new("https://example.com/path");
        e.click(10, 80, 2); // inside "example"
        e.key(k(KeyCode::Char('x')));
        assert_eq!(e.text(), "https://x.com/path");
    }

    #[test]
    fn triple_click_selects_everything() {
        let mut e = UrlEdit::new("https://a.com/");
        e.click(3, 80, 1);
        e.click(3, 80, 3);
        e.key(k(KeyCode::Char('x')));
        assert_eq!(e.text(), "x");
    }

    #[test]
    fn drag_and_shift_arrows_extend_the_selection() {
        let mut e = UrlEdit::new("https://a.com/");
        e.click(8, 80, 1);
        e.drag(10, 80); // "a."
        e.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT)); // "a.c"
        e.key(k(KeyCode::Backspace));
        assert_eq!(e.text(), "https://om/");
    }

    #[test]
    fn ctrl_w_deletes_one_url_segment() {
        let mut e = UrlEdit::new("https://a.com/path");
        e.key(k(KeyCode::End));
        e.key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(e.text(), "https://a.com/");
    }

    #[test]
    fn long_urls_scroll_to_keep_the_cursor_visible() {
        let mut e = UrlEdit::new("abcdefghij");
        e.key(k(KeyCode::End));
        assert_eq!(e.scroll(4), 7); // shows "hij" plus the cursor cell
        e.click(0, 4, 1);
        assert_eq!(e.cur, 7);
    }

    #[test]
    fn buttons_record_their_click_spans() {
        let mut l = Line::new(0, None, Palette::DEFAULT, true);
        l.gap();
        l.button(Icon::Back, Act::Back);
        l.button(Icon::Camera, Act::Screenshot);
        let (_, hits, slots) = l.finish();
        assert_eq!((hits[0].x0, hits[0].x1, hits[0].act), (1, 5, Act::Back));
        assert_eq!((hits[1].x0, hits[1].x1), (5, 9));
        assert_eq!(slots.iter().map(|s| (s.0, s.3)).collect::<Vec<_>>(), [(2, 2), (6, 2)]);
    }

    #[test]
    fn translucent_theme_colors_blend_over_their_base() {
        assert_eq!(parse_hex("#ffffff00", (10, 20, 30)), Some((10, 20, 30)));
        assert_eq!(parse_hex("#ff0000", (0, 0, 0)), Some((255, 0, 0)));
        assert_eq!(parse_hex("#ffffff80", (0, 0, 0)), Some((128, 128, 128)));
    }

    #[test]
    fn clip_marks_truncation() {
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 4), "abc");
    }

    #[test]
    fn octant_pages_are_laid_out_at_two_css_px_a_pixel() {
        // 200x50 cells = 400x200 octant pixels.
        let s = octant_stream_size(200, 50, false);
        assert_eq!((s.viewport, s.max_frame, s.dpr), ((800, 400), (800, 400), 1.0));
    }

    #[test]
    fn narrow_octant_panes_keep_a_desktop_width_layout() {
        // 40 cols would be a 160 px phone layout; keep 640 px at the pane's shape.
        let s = octant_stream_size(40, 30, false);
        assert_eq!(s.viewport, (640, 960));
    }
}
