//! Native macOS Accessibility (AX) + CoreGraphics UI inspection and control for Voicebot.
//!
//! Design principles:
//! - Zero Swift required: uses macOS C APIs (`ApplicationServices`, `CoreFoundation`, `CoreGraphics`)
//!   directly from Rust inside Zana.app, reusing Zana's existing Accessibility and Screen Recording grants.
//! - Accessibility first, pixels second: walks the target app's AX tree into a numbered table (`#1..#N`)
//!   so Voicebot can press, focus, or type into controls directly (`AXPress` / `AXValue`) without
//!   stealing the user's cursor. Falls back to `CGEvent` clicks/drags/scrolls when needed.
//! - Fail-closed credential protection: `AXSecureTextField` and password controls are never read, listed,
//!   typed into, or clicked; ordinary fields whose labels indicate credentials/secrets never expose `AXValue`.
//! - Stale-target guard: retained element snapshots are re-verified against live AX state before acting.
//! - Safety floor: irreversible controls (send, delete, pay, quit, etc.) require explicit confirmation
//!   verified on a subsequent user turn before acting.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const DEFAULT_ELEMENT_LIMIT: usize = 50;
pub const MAX_ELEMENT_LIMIT: usize = 150;
pub const MAX_OVERLAY_ITEMS: usize = 24;
pub const DEFAULT_OVERLAY_DURATION_SECS: u32 = 25;
pub const MIN_OVERLAY_DURATION_SECS: u32 = 2;
pub const MAX_OVERLAY_DURATION_SECS: u32 = 120;
const MAX_TEXT_CHARS: usize = 160;
const MAX_VALUE_CHARS: usize = 80;
const STALE_CENTER_TOLERANCE_PT: f64 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DisplayRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiElement {
    pub id: usize,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub enabled: bool,
    /// `[x, y, width, height]` in macOS global display points.
    pub bounds: [f64; 4],
    /// Non-null when the control sits inside an open `"menu"`, `"popover"`, `"sheet"`, or `"dialog"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    /// Context text from an enclosing dialog/sheet, used for safety checks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialog_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiTable {
    pub table_id: String,
    pub app: String,
    pub pid: i32,
    pub window: String,
    pub display: DisplayRect,
    pub elements: Vec<UiElement>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiScreenshot {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub image_width: u32,
    #[serde(default)]
    pub image_height: u32,
    pub display: DisplayRect,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiActionResult {
    pub ok: bool,
    pub via: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub needs_confirmation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub stale_target: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

impl UiActionResult {
    pub fn success(via: &str, message: impl Into<String>, target: Option<String>) -> Self {
        Self {
            ok: true,
            via: via.to_string(),
            message: Some(message.into()),
            needs_confirmation: false,
            reason: None,
            stale_target: false,
            target,
        }
    }

    pub fn confirm(reason: impl Into<String>, target: Option<String>) -> Self {
        let reason = reason.into();
        Self {
            ok: false,
            via: "confirmation_required".to_string(),
            message: Some(reason.clone()),
            needs_confirmation: true,
            reason: Some(reason),
            stale_target: false,
            target,
        }
    }

    pub fn stale(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            ok: false,
            via: "stale_target".to_string(),
            message: Some(reason.clone()),
            needs_confirmation: false,
            reason: Some(reason),
            stale_target: true,
            target: None,
        }
    }

    pub fn failed(via: &str, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            ok: false,
            via: via.to_string(),
            message: Some(reason.clone()),
            needs_confirmation: false,
            reason: Some(reason),
            stale_target: false,
            target: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MouseActionRequest {
    /// `"click"`, `"double_click"`, `"right_click"`, `"move"`, `"drag"`, or `"scroll"`.
    pub action: String,
    /// Target X coordinate (display points, or `0..1000` when `norm == true`).
    pub x: Option<f64>,
    /// Target Y coordinate (display points, or `0..1000` when `norm == true`).
    pub y: Option<f64>,
    /// Drag end X coordinate (same space as `x`).
    pub x2: Option<f64>,
    /// Drag end Y coordinate (same space as `y`).
    pub y2: Option<f64>,
    /// Horizontal scroll delta in pixels (positive scrolls right).
    #[serde(default)]
    pub dx: i32,
    /// Vertical scroll delta in pixels (positive scrolls down).
    #[serde(default)]
    pub dy: i32,
    /// When true, `x`/`y`/`x2`/`y2` are normalized `0..1000` coordinates on the main display.
    #[serde(default)]
    pub norm: bool,
    /// Set by Voicebot only after verifying explicit user confirmation on a subsequent turn.
    #[serde(default)]
    pub confirmed: bool,
}

// ---------------------------------------------------------------------------
// Transparent click-through screen annotation overlay types & pure state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayRequest {
    /// `"circle"`, `"box"`, `"highlight"`, `"arrow"`, `"write"`, `"note"`, `"step"`, or `"clear"`
    /// (aliases: `"ellipse"`, `"rect"`, `"text"`, `"label"`, `"card"`).
    pub shape: String,
    /// Normalized `0..1000` X coordinate on the main display.
    pub x: Option<f64>,
    /// Normalized `0..1000` Y coordinate on the main display.
    pub y: Option<f64>,
    /// Normalized `0..1000` width for `"box"` / `"highlight"`.
    pub width: Option<f64>,
    /// Normalized `0..1000` height for `"box"` / `"highlight"`.
    pub height: Option<f64>,
    /// Normalized `0..1000` end X coordinate for `"arrow"` (or opposite corner for `"box"` / `"highlight"`).
    pub x2: Option<f64>,
    /// Normalized `0..1000` end Y coordinate for `"arrow"` (or opposite corner for `"box"` / `"highlight"`).
    pub y2: Option<f64>,
    /// Normalized `0..1000` radius for `"circle"`.
    pub radius: Option<f64>,
    /// Label, written callout, or note card text.
    pub text: Option<String>,
    /// Named palette color (`cyan`, `blue`, `green`, `amber`, `orange`, `red`, `purple`, `pink`, `white`)
    /// or `#RRGGBB` hex.
    pub color: Option<String>,
    /// Optional `inspect_ui` table_id to anchor directly onto an Accessibility element.
    pub table_id: Option<String>,
    /// Optional `inspect_ui` element_id to anchor directly onto an Accessibility element.
    pub element_id: Option<usize>,
    /// Step number (`1..=99`) for `"step"` badges.
    pub step: Option<u32>,
    /// When true, replaces any existing drawings on screen instead of adding to them.
    #[serde(default)]
    pub replace: bool,
    /// Auto-fade duration in seconds (`2..=120`, default `25`).
    pub duration_seconds: Option<u32>,
}

/// Resolution-independent annotation rendered by `src-ui/overlay.html` (`0.0..=1.0` fractions of the main display).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayItem {
    pub id: u64,
    pub shape: String,
    pub x: f64,
    pub y: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x2: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y2: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub color: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    #[serde(default)]
    pub anchored: bool,
    pub ttl_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayUpdate {
    pub generation: u64,
    pub items: Vec<OverlayItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayDrawResult {
    pub ok: bool,
    pub message: String,
    pub active_count: usize,
    pub cleared: bool,
}

pub fn canonical_overlay_shape(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "circle" | "ellipse" | "ring" => Ok("circle"),
        "box" | "rect" | "rectangle" => Ok("box"),
        "highlight" | "marker" => Ok("highlight"),
        "arrow" | "point" | "pointer" => Ok("arrow"),
        "write" | "text" | "label" => Ok("write"),
        "note" | "card" | "callout" => Ok("note"),
        "step" | "badge" => Ok("step"),
        "clear" | "erase" | "hide" | "none" => Ok("clear"),
        other => Err(format!(
            "Unsupported draw shape '{other}'. Use circle, box, highlight, arrow, write, note, step, or clear."
        )),
    }
}

/// Resolve a color name or `#RRGGBB` hex against a strict allowlist (never passes raw CSS).
pub fn resolve_overlay_color(raw: Option<&str>, shape: &str) -> String {
    let default = if shape == "highlight" {
        "#FBBF24"
    } else {
        "#38BDF8"
    };
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return default.to_string();
    };
    match s.to_ascii_lowercase().as_str() {
        "cyan" | "teal" | "aqua" => "#38BDF8".into(),
        "blue" | "indigo" => "#60A5FA".into(),
        "green" | "emerald" | "lime" => "#34D399".into(),
        "amber" | "yellow" | "gold" => "#FBBF24".into(),
        "orange" => "#FB923C".into(),
        "red" | "coral" | "rose" => "#F87171".into(),
        "purple" | "violet" | "magenta" => "#A78BFA".into(),
        "pink" => "#F472B6".into(),
        "white" | "light" => "#F8FAFC".into(),
        other => {
            if other.len() == 7
                && other.starts_with('#')
                && other[1..].bytes().all(|b| b.is_ascii_hexdigit())
            {
                other.to_ascii_uppercase()
            } else {
                default.to_string()
            }
        }
    }
}

/// Sanitize overlay display text: preserve newlines when `allow_newlines` is true, strip control/invisible chars.
pub fn clean_overlay_text(raw: &str, max_chars: usize, allow_newlines: bool) -> Option<String> {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    let mut count = 0usize;
    let mut prev_space = true;
    let mut consecutive_newlines = 0usize;
    for ch in raw.chars() {
        if is_invisible_format_char(ch) {
            continue;
        }
        if ch == '\n' && allow_newlines {
            if !out.is_empty() && consecutive_newlines < 2 && count < max_chars {
                if out.ends_with(' ') {
                    out.pop();
                    count = count.saturating_sub(1);
                }
                out.push('\n');
                count += 1;
                consecutive_newlines += 1;
                prev_space = true;
            }
            continue;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space && count < max_chars {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
            continue;
        }
        if count >= max_chars {
            break;
        }
        out.push(ch);
        count += 1;
        prev_space = false;
        consecutive_newlines = 0;
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn norm1000_unit(v: f64) -> Result<f64, String> {
    if !v.is_finite() {
        return Err("Drawing coordinates must be finite numbers.".into());
    }
    Ok((v.clamp(0.0, 1000.0)) / 1000.0)
}

fn auto_arrow_tail(head_x: f64, head_y: f64) -> (f64, f64) {
    // Keep pointer arrows crisp and close (~6-7% of screen) pointing inward toward the target.
    let dx = if head_x > 0.5 { -0.065 } else { 0.065 };
    let dy = if head_y > 0.5 { -0.07 } else { 0.07 };
    (
        (head_x + dx).clamp(0.04, 0.96),
        (head_y + dy).clamp(0.06, 0.94),
    )
}

fn element_bounds_to_unit_rect(
    bounds: [f64; 4],
    display: DisplayRect,
) -> Result<(f64, f64, f64, f64), String> {
    if display.width <= 0.0 || display.height <= 0.0 {
        return Err("Display dimensions are unavailable.".into());
    }
    let (bx, by, bw, bh) = (bounds[0], bounds[1], bounds[2], bounds[3]);
    let right = display.x + display.width;
    let bottom = display.y + display.height;
    if bx + bw <= display.x || bx >= right || by + bh <= display.y || by >= bottom {
        return Err(
            "That control is on a secondary display; screen drawings currently appear on the main display only."
                .into(),
        );
    }
    let x0 = bx.clamp(display.x, right);
    let y0 = by.clamp(display.y, bottom);
    let x1 = (bx + bw).clamp(display.x, right);
    let y1 = (by + bh).clamp(display.y, bottom);
    let nx = (x0 - display.x) / display.width;
    let ny = (y0 - display.y) / display.height;
    let nw = ((x1 - x0) / display.width).max(0.012);
    let nh = ((y1 - y0) / display.height).max(0.016);
    Ok((nx, ny, nw.min(1.0 - nx), nh.min(1.0 - ny)))
}

struct StoredOverlayEntry {
    item: OverlayItem,
    expires_at: Instant,
}

pub struct OverlayStore {
    generation: u64,
    next_id: u64,
    entries: Vec<StoredOverlayEntry>,
}

impl Default for OverlayStore {
    fn default() -> Self {
        Self::new()
    }
}

impl OverlayStore {
    pub fn new() -> Self {
        Self {
            generation: 0,
            next_id: 1,
            entries: Vec::new(),
        }
    }

    fn snapshot(&self, now: Instant) -> OverlayUpdate {
        let items = self
            .entries
            .iter()
            .filter_map(|e| {
                let rem = e.expires_at.checked_duration_since(now)?;
                let mut item = e.item.clone();
                item.ttl_ms = rem.as_millis().min(u64::MAX as u128) as u64;
                Some(item)
            })
            .collect();
        OverlayUpdate {
            generation: self.generation,
            items,
        }
    }

    fn next_wait(&self, now: Instant) -> Option<Duration> {
        self.entries
            .iter()
            .filter_map(|e| e.expires_at.checked_duration_since(now))
            .min()
    }

    pub fn clear(&mut self) -> OverlayUpdate {
        self.entries.clear();
        self.generation += 1;
        OverlayUpdate {
            generation: self.generation,
            items: Vec::new(),
        }
    }

    pub fn prune_expired(&mut self, now: Instant) -> (Option<OverlayUpdate>, Option<Duration>) {
        let before = self.entries.len();
        self.entries.retain(|e| e.expires_at > now);
        let next = self.next_wait(now);
        if self.entries.len() == before {
            return (None, next);
        }
        self.generation += 1;
        (Some(self.snapshot(now)), next)
    }

    pub fn current_snapshot(&mut self, now: Instant) -> OverlayUpdate {
        self.entries.retain(|e| e.expires_at > now);
        self.snapshot(now)
    }

    fn next_stacked_y(&self, base_y: f64, col_x: f64) -> f64 {
        let nearby = self
            .entries
            .iter()
            .filter(|e| {
                !e.item.anchored
                    && matches!(e.item.shape.as_str(), "note" | "write")
                    && (e.item.x - col_x).abs() < 0.16
            })
            .count();
        (base_y + (nearby as f64) * 0.15).min(0.76)
    }

    pub fn apply(
        &mut self,
        req: &OverlayRequest,
        display: DisplayRect,
        element_anchor: Option<([f64; 4], String)>,
        now: Instant,
    ) -> Result<(OverlayUpdate, OverlayDrawResult, Option<Duration>), String> {
        self.entries.retain(|e| e.expires_at > now);
        let shape = canonical_overlay_shape(&req.shape)?;
        if shape == "clear" {
            let update = self.clear();
            let result = OverlayDrawResult {
                ok: true,
                message: "Cleared all screen drawings.".into(),
                active_count: 0,
                cleared: true,
            };
            return Ok((update, result, None));
        }

        let color = resolve_overlay_color(req.color.as_deref(), shape);
        let max_text = match shape {
            "note" => 400,
            "write" => 160,
            _ => 90,
        };
        let text = req
            .text
            .as_deref()
            .and_then(|t| clean_overlay_text(t, max_text, shape == "note"));
        if matches!(shape, "write" | "note") && text.is_none() {
            return Err(format!("text is required when drawing a '{shape}'."));
        }

        let duration_secs = req
            .duration_seconds
            .unwrap_or(DEFAULT_OVERLAY_DURATION_SECS)
            .clamp(MIN_OVERLAY_DURATION_SECS, MAX_OVERLAY_DURATION_SECS);
        let ttl = Duration::from_secs(duration_secs as u64);

        let anchor_rect = match element_anchor {
            Some((bounds, desc)) => Some((element_bounds_to_unit_rect(bounds, display)?, desc)),
            None => None,
        };

        let id = self.next_id;
        self.next_id += 1;

        let (item, summary_target) = match shape {
            "circle" => {
                if let Some(((nx, ny, nw, nh), desc)) = anchor_rect {
                    (
                        OverlayItem {
                            id,
                            shape: shape.into(),
                            x: nx + nw * 0.5,
                            y: ny + nh * 0.5,
                            w: Some(nw),
                            h: Some(nh),
                            x2: None,
                            y2: None,
                            radius: None,
                            text,
                            color,
                            step: None,
                            anchored: true,
                            ttl_ms: ttl.as_millis() as u64,
                        },
                        format!("around {desc}"),
                    )
                } else {
                    let (Some(rx), Some(ry)) = (req.x, req.y) else {
                        return Err(
                            "circle requires x and y (0..1000) or table_id + element_id.".into(),
                        );
                    };
                    let cx = norm1000_unit(rx)?;
                    let cy = norm1000_unit(ry)?;
                    let rad = match req.radius {
                        Some(r) if r.is_finite() => r.clamp(8.0, 350.0) / 1000.0,
                        Some(_) => return Err("radius must be a finite number.".into()),
                        None => 0.038,
                    };
                    (
                        OverlayItem {
                            id,
                            shape: shape.into(),
                            x: cx,
                            y: cy,
                            w: None,
                            h: None,
                            x2: None,
                            y2: None,
                            radius: Some(rad),
                            text,
                            color,
                            step: None,
                            anchored: false,
                            ttl_ms: ttl.as_millis() as u64,
                        },
                        "on screen".into(),
                    )
                }
            }
            "box" | "highlight" => {
                if let Some(((nx, ny, nw, nh), desc)) = anchor_rect {
                    (
                        OverlayItem {
                            id,
                            shape: shape.into(),
                            x: nx,
                            y: ny,
                            w: Some(nw),
                            h: Some(nh),
                            x2: None,
                            y2: None,
                            radius: None,
                            text,
                            color,
                            step: None,
                            anchored: true,
                            ttl_ms: ttl.as_millis() as u64,
                        },
                        format!("around {desc}"),
                    )
                } else if let (Some(rx), Some(ry), Some(rx2), Some(ry2)) =
                    (req.x, req.y, req.x2, req.y2)
                {
                    let ux1 = norm1000_unit(rx)?;
                    let uy1 = norm1000_unit(ry)?;
                    let ux2 = norm1000_unit(rx2)?;
                    let uy2 = norm1000_unit(ry2)?;
                    let nx = ux1.min(ux2);
                    let ny = uy1.min(uy2);
                    let nw = (ux2 - ux1).abs().max(0.015).min(1.0 - nx);
                    let nh = (uy2 - uy1).abs().max(0.02).min(1.0 - ny);
                    (
                        OverlayItem {
                            id,
                            shape: shape.into(),
                            x: nx,
                            y: ny,
                            w: Some(nw),
                            h: Some(nh),
                            x2: None,
                            y2: None,
                            radius: None,
                            text,
                            color,
                            step: None,
                            anchored: false,
                            ttl_ms: ttl.as_millis() as u64,
                        },
                        "on screen".into(),
                    )
                } else {
                    let (Some(rx), Some(ry)) = (req.x, req.y) else {
                        return Err(format!(
                            "{shape} requires x and y (0..1000) or table_id + element_id."
                        ));
                    };
                    let cx = norm1000_unit(rx)?;
                    let cy = norm1000_unit(ry)?;
                    let nw = match req.width {
                        Some(w) if w.is_finite() => w.clamp(15.0, 950.0) / 1000.0,
                        Some(_) => return Err("width must be a finite number.".into()),
                        None => 0.14,
                    };
                    let nh = match req.height {
                        Some(h) if h.is_finite() => h.clamp(18.0, 950.0) / 1000.0,
                        Some(_) => return Err("height must be a finite number.".into()),
                        None => 0.06,
                    };
                    let nx = (cx - nw * 0.5).clamp(0.0, (1.0 - nw).max(0.0));
                    let ny = (cy - nh * 0.5).clamp(0.0, (1.0 - nh).max(0.0));
                    (
                        OverlayItem {
                            id,
                            shape: shape.into(),
                            x: nx,
                            y: ny,
                            w: Some(nw),
                            h: Some(nh),
                            x2: None,
                            y2: None,
                            radius: None,
                            text,
                            color,
                            step: None,
                            anchored: false,
                            ttl_ms: ttl.as_millis() as u64,
                        },
                        "on screen".into(),
                    )
                }
            }
            "arrow" => {
                if let Some(((nx, ny, nw, nh), desc)) = anchor_rect {
                    let head_x = nx + nw * 0.5;
                    let head_y = ny + nh * 0.5;
                    let (tail_x, tail_y) = match (req.x, req.y) {
                        (Some(rx), Some(ry)) => (norm1000_unit(rx)?, norm1000_unit(ry)?),
                        _ => auto_arrow_tail(head_x, head_y),
                    };
                    (
                        OverlayItem {
                            id,
                            shape: shape.into(),
                            x: tail_x,
                            y: tail_y,
                            w: None,
                            h: None,
                            x2: Some(head_x),
                            y2: Some(head_y),
                            radius: None,
                            text,
                            color,
                            step: None,
                            anchored: true,
                            ttl_ms: ttl.as_millis() as u64,
                        },
                        format!("to {desc}"),
                    )
                } else if let (Some(rx), Some(ry), Some(rx2), Some(ry2)) =
                    (req.x, req.y, req.x2, req.y2)
                {
                    (
                        OverlayItem {
                            id,
                            shape: shape.into(),
                            x: norm1000_unit(rx)?,
                            y: norm1000_unit(ry)?,
                            w: None,
                            h: None,
                            x2: Some(norm1000_unit(rx2)?),
                            y2: Some(norm1000_unit(ry2)?),
                            radius: None,
                            text,
                            color,
                            step: None,
                            anchored: false,
                            ttl_ms: ttl.as_millis() as u64,
                        },
                        "on screen".into(),
                    )
                } else if let (Some(rx), Some(ry)) = (req.x, req.y) {
                    let head_x = norm1000_unit(rx)?;
                    let head_y = norm1000_unit(ry)?;
                    let (tail_x, tail_y) = auto_arrow_tail(head_x, head_y);
                    (
                        OverlayItem {
                            id,
                            shape: shape.into(),
                            x: tail_x,
                            y: tail_y,
                            w: None,
                            h: None,
                            x2: Some(head_x),
                            y2: Some(head_y),
                            radius: None,
                            text,
                            color,
                            step: None,
                            anchored: false,
                            ttl_ms: ttl.as_millis() as u64,
                        },
                        "on screen".into(),
                    )
                } else {
                    return Err("arrow requires x and y (0..1000) or table_id + element_id.".into());
                }
            }
            "step" => {
                let num = req.step.unwrap_or(1).clamp(1, 99);
                if let Some(((nx, ny, _nw, _nh), desc)) = anchor_rect {
                    (
                        OverlayItem {
                            id,
                            shape: shape.into(),
                            x: nx,
                            y: ny,
                            w: None,
                            h: None,
                            x2: None,
                            y2: None,
                            radius: None,
                            text,
                            color,
                            step: Some(num),
                            anchored: true,
                            ttl_ms: ttl.as_millis() as u64,
                        },
                        format!("at {desc}"),
                    )
                } else {
                    let (Some(rx), Some(ry)) = (req.x, req.y) else {
                        return Err(
                            "step requires x and y (0..1000) or table_id + element_id.".into()
                        );
                    };
                    (
                        OverlayItem {
                            id,
                            shape: shape.into(),
                            x: norm1000_unit(rx)?,
                            y: norm1000_unit(ry)?,
                            w: None,
                            h: None,
                            x2: None,
                            y2: None,
                            radius: None,
                            text,
                            color,
                            step: Some(num),
                            anchored: false,
                            ttl_ms: ttl.as_millis() as u64,
                        },
                        "on screen".into(),
                    )
                }
            }
            "write" => {
                let (ux, uy, anchored, desc) = if let Some(((nx, ny, nw, nh), desc)) = anchor_rect {
                    (
                        nx + nw * 0.5,
                        (ny - 0.025).max(0.04).min(ny + nh),
                        true,
                        format!("near {desc}"),
                    )
                } else {
                    let ux = match req.x {
                        Some(v) => norm1000_unit(v)?,
                        None => 0.5,
                    };
                    let uy = match req.y {
                        Some(v) => norm1000_unit(v)?,
                        None => {
                            if req.replace {
                                0.14
                            } else {
                                self.next_stacked_y(0.14, ux)
                            }
                        }
                    };
                    (ux, uy, false, "on screen".into())
                };
                (
                    OverlayItem {
                        id,
                        shape: shape.into(),
                        x: ux,
                        y: uy,
                        w: None,
                        h: None,
                        x2: None,
                        y2: None,
                        radius: None,
                        text,
                        color,
                        step: None,
                        anchored,
                        ttl_ms: ttl.as_millis() as u64,
                    },
                    desc,
                )
            }
            "note" => {
                let (ux, uy, x2, y2, anchored, desc) =
                    if let Some(((nx, ny, nw, nh), desc)) = anchor_rect {
                        let cx = nx + nw * 0.5;
                        let cy = ny + nh * 0.5;
                        // Place card beside the element on whichever side has more room.
                        let card_x = if cx < 0.58 {
                            (nx + nw + 0.03).min(0.76)
                        } else {
                            (nx - 0.24).max(0.04)
                        };
                        let card_y = cy.clamp(0.08, 0.78);
                        (
                            card_x,
                            card_y,
                            Some(cx),
                            Some(cy),
                            true,
                            format!("near {desc}"),
                        )
                    } else {
                        let ux = match req.x {
                            Some(v) => norm1000_unit(v)?,
                            None => 0.74,
                        };
                        let uy = match req.y {
                            Some(v) => norm1000_unit(v)?,
                            None => {
                                if req.replace {
                                    0.14
                                } else {
                                    self.next_stacked_y(0.14, ux)
                                }
                            }
                        };
                        (ux, uy, None, None, false, "on screen".into())
                    };
                (
                    OverlayItem {
                        id,
                        shape: shape.into(),
                        x: ux,
                        y: uy,
                        w: None,
                        h: None,
                        x2,
                        y2,
                        radius: None,
                        text,
                        color,
                        step: None,
                        anchored,
                        ttl_ms: ttl.as_millis() as u64,
                    },
                    desc,
                )
            }
            _ => unreachable!(),
        };

        if req.replace {
            self.entries.clear();
        }
        self.entries.push(StoredOverlayEntry {
            item,
            expires_at: now + ttl,
        });
        while self.entries.len() > MAX_OVERLAY_ITEMS {
            self.entries.remove(0);
        }
        self.generation += 1;

        let update = self.snapshot(now);
        let next_wait = self.next_wait(now);
        let verb = match shape {
            "write" => "Wrote text",
            "note" => "Placed note",
            "circle" => "Drew circle",
            "box" => "Drew box",
            "highlight" => "Highlighted area",
            "arrow" => "Drew arrow",
            "step" => "Placed step badge",
            _ => "Drew annotation",
        };
        let result = OverlayDrawResult {
            ok: true,
            message: format!("{verb} {summary_target}."),
            active_count: update.items.len(),
            cleared: false,
        };
        Ok((update, result, next_wait))
    }
}

static OVERLAY_STORE: OnceLock<Mutex<OverlayStore>> = OnceLock::new();
static OVERLAY_WINDOW_NUMBER: AtomicI64 = AtomicI64::new(0);
static SCREENSHOT_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn register_overlay_window_number(window_number: i64) {
    if window_number > 0 {
        OVERLAY_WINDOW_NUMBER.store(window_number, Ordering::Relaxed);
    }
}

fn overlay_store() -> &'static Mutex<OverlayStore> {
    OVERLAY_STORE.get_or_init(|| Mutex::new(OverlayStore::new()))
}

pub fn overlay_snapshot() -> OverlayUpdate {
    overlay_store()
        .lock()
        .map(|mut guard| guard.current_snapshot(Instant::now()))
        .unwrap_or(OverlayUpdate {
            generation: 0,
            items: Vec::new(),
        })
}

pub fn apply_overlay_request(
    req: &OverlayRequest,
) -> Result<(OverlayUpdate, OverlayDrawResult, Option<Duration>), String> {
    let shape = canonical_overlay_shape(&req.shape)?;
    if shape == "clear" {
        let mut guard = overlay_store()
            .lock()
            .map_err(|_| "Overlay store lock failed".to_string())?;
        return guard.apply(
            req,
            DisplayRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            None,
            Instant::now(),
        );
    }

    let tid = req
        .table_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let anchor = match (tid, req.element_id) {
        (Some(t), Some(eid)) => Some(lookup_element_bounds(t, eid)?),
        (Some(_), None) | (None, Some(_)) => {
            return Err(
                "Both table_id and element_id are required to anchor onto a UI control.".into(),
            );
        }
        (None, None) => None,
    };

    #[cfg(target_os = "macos")]
    let display = main_display_rect();
    #[cfg(not(target_os = "macos"))]
    let display = DisplayRect {
        x: 0.0,
        y: 0.0,
        width: 1920.0,
        height: 1080.0,
    };

    let mut guard = overlay_store()
        .lock()
        .map_err(|_| "Overlay store lock failed".to_string())?;
    guard.apply(req, display, anchor, Instant::now())
}

pub fn prune_expired_overlay() -> (Option<OverlayUpdate>, Option<Duration>) {
    match overlay_store().lock() {
        Ok(mut guard) => guard.prune_expired(Instant::now()),
        Err(_) => (None, None),
    }
}

pub fn clear_overlay_state() -> OverlayUpdate {
    overlay_store()
        .lock()
        .map(|mut guard| guard.clear())
        .unwrap_or(OverlayUpdate {
            generation: 0,
            items: Vec::new(),
        })
}

// ---------------------------------------------------------------------------
// Pure, cross-platform logic (tested directly by cargo test)
// ---------------------------------------------------------------------------

/// Strip invisible format/control characters, collapse whitespace, and cap length.
pub fn clean_text(raw: &str, max_chars: usize) -> Option<String> {
    let mut cleaned = String::with_capacity(raw.len().min(max_chars));
    let mut last_was_space = true;
    let mut count = 0usize;
    for ch in raw.chars() {
        if is_invisible_format_char(ch) {
            continue;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !last_was_space && count < max_chars {
                cleaned.push(' ');
                count += 1;
                last_was_space = true;
            }
            continue;
        }
        if count >= max_chars {
            break;
        }
        cleaned.push(ch);
        count += 1;
        last_was_space = false;
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn is_invisible_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
    )
}

/// Fold common Latin diacritics, fullwidth ASCII, and Cyrillic/Greek lookalike confusables to
/// lowercase ASCII so homoglyphs like Cyrillic `е` in `"Sеnd"` cannot bypass safety checks.
fn fold_confusable(ch: char) -> Option<char> {
    // Fullwidth ASCII (！..～)
    if ('\u{FF01}'..='\u{FF5E}').contains(&ch) {
        return char::from_u32(ch as u32 - 0xFEE0).map(|c| c.to_ascii_lowercase());
    }
    // Combining diacritical marks are stripped so decomposed e + \u0301 -> e.
    if ('\u{0300}'..='\u{036F}').contains(&ch) {
        return None;
    }
    let mapped = match ch {
        // Common Latin diacritics
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => {
            'a'
        }
        'ç' | 'ć' | 'č' | 'Ç' | 'Ć' | 'Č' => 'c',
        'ď' | 'đ' | 'Ď' | 'Đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' | 'È' | 'É' | 'Ê' | 'Ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' | 'Ì' | 'Í' | 'Î' | 'Ï' => 'i',
        'ñ' | 'ń' | 'ň' | 'Ñ' | 'Ń' | 'Ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' => {
            'o'
        }
        'ř' | 'ŕ' | 'Ř' | 'Ŕ' => 'r',
        'ś' | 'š' | 'ş' | 'Ś' | 'Š' | 'Ş' => 's',
        'ť' | 'ţ' | 'Ť' | 'Ţ' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'Ù' | 'Ú' | 'Û' | 'Ü' => 'u',
        'ý' | 'ÿ' | 'Ý' | 'Ÿ' => 'y',
        'ź' | 'ż' | 'ž' | 'Ź' | 'Ż' | 'Ž' => 'z',
        // Cyrillic lookalikes
        'а' | 'А' => 'a',
        'в' | 'В' => 'b',
        'с' | 'С' => 'c',
        'ԁ' | 'Ԁ' => 'd',
        'е' | 'Е' | 'ё' | 'Ё' => 'e',
        'һ' | 'Һ' | 'н' | 'Н' => 'h',
        'і' | 'І' | 'ї' | 'Ї' => 'i',
        'ј' | 'Ј' => 'j',
        'к' | 'К' | 'қ' => 'k',
        'м' | 'М' => 'm',
        'о' | 'О' => 'o',
        'р' | 'Р' => 'p',
        'ѕ' | 'Ѕ' => 's',
        'т' | 'Т' => 't',
        'у' | 'У' => 'y',
        'х' | 'Х' => 'x',
        // Greek lookalikes
        'α' | 'Α' => 'a',
        'β' | 'Β' => 'b',
        'ε' | 'Ε' => 'e',
        'ι' | 'Ι' => 'i',
        'κ' | 'Κ' => 'k',
        'μ' | 'Μ' => 'm',
        'ν' | 'Ν' => 'n',
        'ο' | 'Ο' => 'o',
        'ρ' | 'Ρ' => 'p',
        'τ' | 'Τ' => 't',
        'υ' | 'Υ' => 'u',
        'χ' | 'Χ' => 'x',
        other => other,
    };
    Some(mapped)
}

/// Fail-closed check for password / secure entry fields by role/subrole.
pub fn is_secure_field(role: &str, subrole: Option<&str>) -> bool {
    let role_l = role.to_ascii_lowercase();
    let sub_l = subrole.unwrap_or("").to_ascii_lowercase();
    role_l.contains("secure")
        || sub_l.contains("secure")
        || role_l.contains("password")
        || sub_l.contains("password")
}

const SENSITIVE_FIELD_WORDS: &[&str] = &[
    "password",
    "passcode",
    "passphrase",
    "pin",
    "cvv",
    "cvc",
    "cid",
    "ssn",
    "secret",
    "token",
    "otp",
    "totp",
    "mfa",
    "2fa",
    "recovery",
];

const SENSITIVE_FIELD_PHRASES: &[(&str, &str)] = &[
    ("api", "key"),
    ("private", "key"),
    ("secret", "key"),
    ("access", "key"),
    ("credit", "card"),
    ("card", "number"),
    ("security", "code"),
    ("verification", "code"),
    ("social", "security"),
];

/// Whether a field's role or descriptive metadata indicates credentials/secrets whose `AXValue`
/// must never be read or sent to a model (covers unmasked / "Show Password" / Electron inputs).
pub fn is_sensitive_field(role: &str, subrole: Option<&str>, label_parts: &[Option<&str>]) -> bool {
    if is_secure_field(role, subrole) {
        return true;
    }
    let joined: String = label_parts
        .iter()
        .flatten()
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    let words = tokenize_words(&joined);
    if words
        .iter()
        .any(|w| SENSITIVE_FIELD_WORDS.contains(&w.as_str()))
    {
        return true;
    }
    for pair in words.windows(2) {
        for &(a, b) in SENSITIVE_FIELD_PHRASES {
            if pair[0] == a && pair[1] == b {
                return true;
            }
        }
    }
    false
}

/// Whether an AX role represents a control a user can act on directly.
pub fn is_actionable_role(role: &str) -> bool {
    matches!(
        role,
        "AXButton"
            | "AXCheckBox"
            | "AXRadioButton"
            | "AXMenuItem"
            | "AXMenuButton"
            | "AXPopUpButton"
            | "AXLink"
            | "AXDisclosureTriangle"
            | "AXTab"
            | "AXTextField"
            | "AXTextArea"
            | "AXSearchField"
            | "AXComboBox"
            | "AXCell"
            | "AXRow"
            | "AXSlider"
            | "AXIncrementor"
            | "AXColorWell"
            | "AXSwitch"
            | "AXSegmentedControl"
    )
}

pub fn is_text_input_role(role: &str) -> bool {
    matches!(
        role,
        "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox"
    )
}

/// Compute the bounding union of one or more displays.
pub fn union_display_rects(rects: &[DisplayRect]) -> Option<DisplayRect> {
    let mut iter = rects.iter().filter(|r| r.width > 0.0 && r.height > 0.0);
    let first = *iter.next()?;
    let mut min_x = first.x;
    let mut min_y = first.y;
    let mut max_x = first.x + first.width;
    let mut max_y = first.y + first.height;
    for r in iter {
        min_x = min_x.min(r.x);
        min_y = min_y.min(r.y);
        max_x = max_x.max(r.x + r.width);
        max_y = max_y.max(r.y + r.height);
    }
    Some(DisplayRect {
        x: min_x,
        y: min_y,
        width: max_x - min_x,
        height: max_y - min_y,
    })
}

/// Map a normalized `0..1000` point (top-left origin) onto macOS display points, clamped inside bounds.
pub fn map_norm1000_to_display(
    nx: f64,
    ny: f64,
    display: DisplayRect,
) -> Result<(f64, f64), String> {
    if !nx.is_finite() || !ny.is_finite() {
        return Err("Coordinates must be finite numbers".into());
    }
    if display.width <= 0.0 || display.height <= 0.0 {
        return Err("Display dimensions are unavailable".into());
    }
    let cx = nx.clamp(0.0, 1000.0) / 1000.0;
    let cy = ny.clamp(0.0, 1000.0) / 1000.0;
    let gx = display.x + cx * (display.width - 1.0).max(0.0);
    let gy = display.y + cy * (display.height - 1.0).max(0.0);
    Ok((gx, gy))
}

/// Clamp a global display point inside the display (or multi-display union) bounds.
pub fn clamp_to_display(x: f64, y: f64, display: DisplayRect) -> Result<(f64, f64), String> {
    if !x.is_finite() || !y.is_finite() {
        return Err("Coordinates must be finite numbers".into());
    }
    if display.width <= 0.0 || display.height <= 0.0 {
        return Err("Display dimensions are unavailable".into());
    }
    let gx = x.clamp(display.x, display.x + (display.width - 1.0).max(0.0));
    let gy = y.clamp(display.y, display.y + (display.height - 1.0).max(0.0));
    Ok((gx, gy))
}

/// Parse pixel `(width, height)` from a JPEG byte stream (SOF0..SOF3 markers).
pub fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 3 < bytes.len() {
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if i + 1 >= bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        let is_sof = matches!(
            marker,
            0xC0 | 0xC1
                | 0xC2
                | 0xC3
                | 0xC5
                | 0xC6
                | 0xC7
                | 0xC9
                | 0xCA
                | 0xCB
                | 0xCD
                | 0xCE
                | 0xCF
        );
        if is_sof && seg_len >= 7 {
            let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
            return None;
        }
        i += seg_len;
    }
    None
}

fn tokenize_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if is_invisible_format_char(ch) {
            continue;
        }
        let Some(folded) = fold_confusable(ch) else {
            continue;
        };
        if folded.is_alphanumeric() {
            for lc in folded.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

const BACKOUT_WORDS: &[&str] = &[
    "cancel", "dismiss", "back", "keep", "never", "abort", "undo", "no", "not",
];

const RISKY_SINGLE_WORDS: &[&str] = &[
    "send",
    "delete",
    "remove",
    "trash",
    "erase",
    "wipe",
    "destroy",
    "purge",
    "pay",
    "buy",
    "purchase",
    "checkout",
    "transfer",
    "wire",
    "publish",
    "post",
    "submit",
    "charge",
    "order",
    "unsubscribe",
    "deactivate",
    "quit",
    "relaunch",
    "restart",
    "shutdown",
    "format",
    "revoke",
    "approve",
    "merge",
    "deploy",
    "confirm",
];

const RISKY_PHRASES: &[(&str, &str)] = &[
    ("sign", "out"),
    ("log", "out"),
    ("close", "all"),
    ("empty", "trash"),
    ("place", "order"),
    ("force", "quit"),
    ("reset", "all"),
    ("clear", "all"),
    ("delete", "all"),
    ("send", "now"),
    ("pay", "now"),
];

fn contains_risky_term(words: &[String]) -> Option<String> {
    for pair in words.windows(2) {
        for &(a, b) in RISKY_PHRASES {
            if pair[0] == a && pair[1] == b {
                return Some(format!("{a} {b}"));
            }
        }
    }
    for word in words {
        if RISKY_SINGLE_WORDS.contains(&word.as_str()) {
            return Some(word.clone());
        }
    }
    None
}

fn is_backout_label(words: &[String]) -> bool {
    !words.is_empty() && words.iter().all(|w| BACKOUT_WORDS.contains(&w.as_str()))
}

/// Detect whether clicking/pressing a UI target looks irreversible or high-risk.
/// Returns `Some(reason)` when the action should ask the user for confirmation first.
pub fn risky_target_reason(
    role: &str,
    label_parts: &[Option<&str>],
    dialog_text: Option<&str>,
    action: &str,
) -> Option<String> {
    if action == "focus" {
        return None;
    }
    let joined_label: String = label_parts
        .iter()
        .flatten()
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    let label_words = tokenize_words(&joined_label);

    if is_backout_label(&label_words) {
        return None;
    }

    if action == "type" && is_text_input_role(role) {
        if is_sensitive_field(role, None, label_parts) {
            return Some(format!(
                "Typing into '{}' looks like a sensitive credential field; ask the user to confirm first.",
                clean_text(&joined_label, 60).unwrap_or_else(|| "this field".into())
            ));
        }
        return None;
    }

    if let Some(hit) = contains_risky_term(&label_words) {
        let desc = clean_text(&joined_label, 60).unwrap_or_else(|| hit.clone());
        return Some(format!(
            "Acting on '{desc}' looks irreversible ({hit}); ask the user to confirm first."
        ));
    }

    if let Some(dlg) = dialog_text {
        let dlg_words = tokenize_words(dlg);
        if let Some(hit) = contains_risky_term(&dlg_words) {
            let desc = clean_text(&joined_label, 60).unwrap_or_else(|| role.to_string());
            return Some(format!(
                "'{desc}' is inside a dialog mentioning '{hit}'; ask the user to confirm first."
            ));
        }
    }

    None
}

/// Re-verification check before acting on a previously indexed `#N` element.
#[derive(Debug, Clone, PartialEq)]
pub struct ElementFingerprint {
    pub pid: i32,
    pub role: String,
    pub name_key: String,
    pub bounds: [f64; 4],
    pub enabled: bool,
}

impl ElementFingerprint {
    pub fn from_parts(
        pid: i32,
        role: &str,
        title: Option<&str>,
        label: Option<&str>,
        placeholder: Option<&str>,
        bounds: [f64; 4],
        enabled: bool,
    ) -> Self {
        let name_key = format!(
            "{}\u{1f}{}\u{1f}{}",
            title.unwrap_or(""),
            label.unwrap_or(""),
            placeholder.unwrap_or("")
        );
        Self {
            pid,
            role: role.to_string(),
            name_key,
            bounds,
            enabled,
        }
    }
}

/// True when `(x, y)` lies inside `frame` (`[left, top, width, height]`, edges included).
#[cfg(any(target_os = "macos", test))]
pub fn point_in_frame(x: f64, y: f64, frame: [f64; 4]) -> bool {
    let [left, top, width, height] = frame;
    (left..=left + width).contains(&x) && (top..=top + height).contains(&y)
}

pub fn verify_fingerprint(
    expected: &ElementFingerprint,
    live: &ElementFingerprint,
) -> Result<(), String> {
    if expected.pid != live.pid {
        return Err(
            "Target application changed since the UI was inspected; call inspect_ui again.".into(),
        );
    }
    if expected.role != live.role {
        return Err(format!(
            "Target element changed role from {} to {}; call inspect_ui again.",
            expected.role, live.role
        ));
    }
    if expected.name_key != live.name_key {
        return Err(
            "Target element label changed since the UI was inspected; call inspect_ui again."
                .into(),
        );
    }
    if !live.enabled {
        return Err("Target element is now disabled.".into());
    }
    let exp_cx = expected.bounds[0] + expected.bounds[2] * 0.5;
    let exp_cy = expected.bounds[1] + expected.bounds[3] * 0.5;
    let live_cx = live.bounds[0] + live.bounds[2] * 0.5;
    let live_cy = live.bounds[1] + live.bounds[3] * 0.5;
    let dist = ((exp_cx - live_cx).powi(2) + (exp_cy - live_cy).powi(2)).sqrt();
    if dist > STALE_CENTER_TOLERANCE_PT {
        return Err(format!(
            "Target element moved by {:.0}pt since inspection; call inspect_ui again.",
            dist
        ));
    }
    Ok(())
}

/// Prioritize overlay layers (`menu`/`popover`/`sheet`/`dialog`), then actionable enabled controls.
pub fn element_priority(el: &UiElement) -> (u8, u8, u8) {
    let layer_rank = match el.layer.as_deref() {
        Some("menu") => 0,
        Some("popover") => 1,
        Some("sheet") => 2,
        Some("dialog") => 3,
        _ => 4,
    };
    let actionable_rank = if is_actionable_role(&el.role) { 0 } else { 1 };
    let enabled_rank = if el.enabled { 0 } else { 1 };
    (layer_rank, actionable_rank, enabled_rank)
}

pub fn describe_element(el: &UiElement) -> String {
    let short_role = el.role.strip_prefix("AX").unwrap_or(&el.role);
    let best_name = el
        .title
        .as_deref()
        .or(el.label.as_deref())
        .or(el.placeholder.as_deref())
        .unwrap_or("");
    if best_name.is_empty() {
        format!("#{} {}", el.id, short_role)
    } else {
        format!("#{} {} '{}'", el.id, short_role, best_name)
    }
}

pub fn dedupe_label_parts<'a>(
    title: Option<&'a str>,
    label: Option<&'a str>,
    placeholder: Option<&'a str>,
) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in [title, label, placeholder].into_iter().flatten() {
        let key = part.to_ascii_lowercase();
        if !key.is_empty() && seen.insert(key) {
            out.push(part);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// macOS native implementation (ApplicationServices + CoreGraphics + AppKit)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[allow(deprecated, unexpected_cfgs)]
mod mac {
    use super::*;
    use cocoa::base::{id, nil};
    use objc::rc::autoreleasepool;
    use objc::{class, msg_send, sel, sel_impl};
    use std::collections::{HashMap, VecDeque};
    use std::ffi::{c_char, c_void, CStr};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type AXUIElementRef = *mut c_void;
    type CGEventRef = *mut c_void;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT32_TYPE: i32 = 3;
    const K_CF_NUMBER_FLOAT64_TYPE: i32 = 13;
    const K_AX_VALUE_CGPOINT_TYPE: i32 = 1;
    const K_AX_VALUE_CGSIZE_TYPE: i32 = 2;

    const K_CG_HID_EVENT_TAP: u32 = 0;
    const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
    const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
    const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
    const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
    const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
    const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
    const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
    const K_CG_SCROLL_EVENT_UNIT_PIXEL: u32 = 0;
    const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;

    const MAX_WALK_NODES: usize = 3500;
    const MAX_WALK_DEPTH: usize = 20;
    const MAX_CHILDREN_PER_NODE: isize = 256;
    const MAX_WALK_DURATION: Duration = Duration::from_millis(1500);
    const AX_MESSAGING_TIMEOUT_SECS: f32 = 0.25;

    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: CFTypeRef);
        fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
        fn CFHash(cf: CFTypeRef) -> usize;
        fn CFEqual(cf1: CFTypeRef, cf2: CFTypeRef) -> u8;
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFBooleanGetTypeID() -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFBooleanGetValue(boolean: CFTypeRef) -> bool;
        fn CFNumberGetValue(number: CFTypeRef, the_type: i32, value_ptr: *mut c_void) -> u8;
        fn CFDictionaryGetValue(dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
        fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
        fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
        fn CFStringCreateWithBytes(
            alloc: CFTypeRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFStringGetLength(the_string: CFStringRef) -> isize;
        fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        static kCFBooleanTrue: CFTypeRef;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
        fn AXUIElementCreateSystemWide() -> AXUIElementRef;
        fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout_in_seconds: f32) -> i32;
        fn AXUIElementCopyAttributeValue(
            element: AXUIElementRef,
            attribute: CFStringRef,
            value: *mut CFTypeRef,
        ) -> i32;
        fn AXUIElementSetAttributeValue(
            element: AXUIElementRef,
            attribute: CFStringRef,
            value: CFTypeRef,
        ) -> i32;
        fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> i32;
        fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut i32) -> i32;
        fn AXUIElementCopyElementAtPosition(
            application: AXUIElementRef,
            x: f32,
            y: f32,
            element: *mut AXUIElementRef,
        ) -> i32;
        fn AXValueGetTypeID() -> usize;
        fn AXValueGetValue(value: CFTypeRef, the_type: i32, value_ptr: *mut c_void) -> bool;
    }

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn IsSecureEventInputEnabled() -> bool;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGGetActiveDisplayList(
            max_displays: u32,
            active_displays: *mut u32,
            display_count: *mut u32,
        ) -> i32;
        fn CGDisplayBounds(display: u32) -> CGRect;
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFArrayRef;
        fn CGRectMakeWithDictionaryRepresentation(dict: CFDictionaryRef, rect: *mut CGRect) -> u8;
        fn CGEventCreate(source: *const c_void) -> CGEventRef;
        fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
        fn CGEventCreateMouseEvent(
            source: *const c_void,
            mouse_type: u32,
            mouse_cursor_position: CGPoint,
            mouse_button: u32,
        ) -> CGEventRef;
        fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
        // Non-variadic CoreGraphics scroll wheel API (safe on ARM64 Darwin ABI).
        fn CGEventCreateScrollWheelEvent2(
            source: *const c_void,
            units: u32,
            wheel_count: u32,
            wheel1: i32,
            wheel2: i32,
            wheel3: i32,
        ) -> CGEventRef;
        fn CGEventPost(tap: u32, event: CGEventRef);
    }

    /// RAII wrapper for owned CoreFoundation / AXUIElement references.
    struct CfOwned(*const c_void);

    // CoreFoundation retain/release is atomic and AXUIElement IPC is thread-safe.
    unsafe impl Send for CfOwned {}

    impl CfOwned {
        fn from_raw(ptr: *const c_void) -> Option<Self> {
            if ptr.is_null() {
                None
            } else {
                Some(Self(ptr))
            }
        }

        fn retain(ptr: *const c_void) -> Option<Self> {
            if ptr.is_null() {
                None
            } else {
                unsafe {
                    CFRetain(ptr);
                }
                Some(Self(ptr))
            }
        }

        fn as_ptr(&self) -> *const c_void {
            self.0
        }

        fn as_ax(&self) -> AXUIElementRef {
            self.0 as AXUIElementRef
        }

        fn cf_hash(&self) -> usize {
            unsafe { CFHash(self.0) }
        }

        fn cf_eq(&self, other: &Self) -> bool {
            unsafe { CFEqual(self.0, other.0) != 0 }
        }
    }

    impl Clone for CfOwned {
        fn clone(&self) -> Self {
            unsafe {
                CFRetain(self.0);
            }
            Self(self.0)
        }
    }

    impl Drop for CfOwned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CFRelease(self.0);
                }
            }
        }
    }

    /// Hash-bucketed visited set keyed by CFHash + CFEqual so cyclic AX trees never loop.
    struct VisitedNodes {
        buckets: HashMap<usize, Vec<CfOwned>>,
    }

    impl VisitedNodes {
        fn new() -> Self {
            Self {
                buckets: HashMap::new(),
            }
        }

        fn insert(&mut self, node: &CfOwned) -> bool {
            let h = node.cf_hash();
            let list = self.buckets.entry(h).or_default();
            if list.iter().any(|existing| existing.cf_eq(node)) {
                return false;
            }
            list.push(node.clone());
            true
        }
    }

    fn cf_string(s: &str) -> Option<CfOwned> {
        let ptr = unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                s.as_ptr(),
                s.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        CfOwned::from_raw(ptr)
    }

    fn cf_to_string(val: CFTypeRef) -> Option<String> {
        if val.is_null() {
            return None;
        }
        unsafe {
            if CFGetTypeID(val) != CFStringGetTypeID() {
                return None;
            }
            let len = CFStringGetLength(val);
            if len <= 0 {
                return Some(String::new());
            }
            let max_size = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
            if max_size <= 0 || max_size > 1_048_576 {
                return None;
            }
            let mut buf = vec![0u8; max_size as usize];
            if CFStringGetCString(
                val,
                buf.as_mut_ptr() as *mut c_char,
                max_size,
                K_CF_STRING_ENCODING_UTF8,
            ) == 0
            {
                return None;
            }
            CStr::from_ptr(buf.as_ptr() as *const c_char)
                .to_str()
                .ok()
                .map(str::to_string)
        }
    }

    fn cf_to_i32(val: CFTypeRef) -> Option<i32> {
        if val.is_null() {
            return None;
        }
        unsafe {
            if CFGetTypeID(val) != CFNumberGetTypeID() {
                return None;
            }
            let mut out: i32 = 0;
            if CFNumberGetValue(
                val,
                K_CF_NUMBER_SINT32_TYPE,
                &mut out as *mut i32 as *mut c_void,
            ) != 0
            {
                Some(out)
            } else {
                None
            }
        }
    }

    fn cf_to_f64(val: CFTypeRef) -> Option<f64> {
        if val.is_null() {
            return None;
        }
        unsafe {
            if CFGetTypeID(val) != CFNumberGetTypeID() {
                return None;
            }
            let mut out: f64 = 0.0;
            if CFNumberGetValue(
                val,
                K_CF_NUMBER_FLOAT64_TYPE,
                &mut out as *mut f64 as *mut c_void,
            ) != 0
            {
                Some(out)
            } else {
                None
            }
        }
    }

    fn set_ax_timeout(el: AXUIElementRef) {
        unsafe {
            AXUIElementSetMessagingTimeout(el, AX_MESSAGING_TIMEOUT_SECS);
        }
    }

    fn ax_copy_attr(el: AXUIElementRef, name: &str) -> Option<CfOwned> {
        let key = cf_string(name)?;
        let mut out: CFTypeRef = std::ptr::null();
        let err = unsafe { AXUIElementCopyAttributeValue(el, key.as_ptr(), &mut out) };
        if err == 0 {
            CfOwned::from_raw(out)
        } else {
            None
        }
    }

    fn ax_string(el: AXUIElementRef, name: &str) -> Option<String> {
        let val = ax_copy_attr(el, name)?;
        cf_to_string(val.as_ptr())
    }

    /// Read `AXValue` as string, boolean, or number (for checkboxes, switches, sliders, text fields).
    fn ax_value_string(el: AXUIElementRef) -> Option<String> {
        let val = ax_copy_attr(el, "AXValue")?;
        let ptr = val.as_ptr();
        unsafe {
            let tid = CFGetTypeID(ptr);
            if tid == CFStringGetTypeID() {
                return cf_to_string(ptr);
            }
            if tid == CFBooleanGetTypeID() {
                return Some(if CFBooleanGetValue(ptr) { "on" } else { "off" }.into());
            }
            if tid == CFNumberGetTypeID() {
                if let Some(n) = cf_to_f64(ptr) {
                    if n.fract() == 0.0 {
                        return Some(format!("{}", n as i64));
                    }
                    return Some(format!("{n:.2}"));
                }
            }
        }
        None
    }

    /// Text of the separate label element a native form links to a field (`AXTitleUIElement`).
    fn ax_linked_title(el: AXUIElementRef) -> Option<String> {
        let linked = ax_copy_attr(el, "AXTitleUIElement")?;
        set_ax_timeout(linked.as_ax());
        ax_string(linked.as_ax(), "AXValue").or_else(|| ax_string(linked.as_ax(), "AXTitle"))
    }

    fn ax_bool(el: AXUIElementRef, name: &str) -> Option<bool> {
        let val = ax_copy_attr(el, name)?;
        unsafe {
            if CFGetTypeID(val.as_ptr()) == CFBooleanGetTypeID() {
                Some(CFBooleanGetValue(val.as_ptr()))
            } else {
                None
            }
        }
    }

    fn ax_bounds(el: AXUIElementRef) -> Option<[f64; 4]> {
        let pos_val = ax_copy_attr(el, "AXPosition")?;
        let size_val = ax_copy_attr(el, "AXSize")?;
        unsafe {
            let ax_val_tid = AXValueGetTypeID();
            if CFGetTypeID(pos_val.as_ptr()) != ax_val_tid
                || CFGetTypeID(size_val.as_ptr()) != ax_val_tid
            {
                return None;
            }
            let mut pt = CGPoint::default();
            let mut sz = CGSize::default();
            if !AXValueGetValue(
                pos_val.as_ptr(),
                K_AX_VALUE_CGPOINT_TYPE,
                &mut pt as *mut CGPoint as *mut c_void,
            ) || !AXValueGetValue(
                size_val.as_ptr(),
                K_AX_VALUE_CGSIZE_TYPE,
                &mut sz as *mut CGSize as *mut c_void,
            ) {
                return None;
            }
            if !pt.x.is_finite()
                || !pt.y.is_finite()
                || !sz.width.is_finite()
                || !sz.height.is_finite()
                || sz.width <= 0.0
                || sz.height <= 0.0
            {
                return None;
            }
            Some([pt.x, pt.y, sz.width, sz.height])
        }
    }

    fn ax_children(el: AXUIElementRef, attr: &str) -> Vec<CfOwned> {
        let Some(val) = ax_copy_attr(el, attr) else {
            return Vec::new();
        };
        unsafe {
            if CFGetTypeID(val.as_ptr()) != CFArrayGetTypeID() {
                return Vec::new();
            }
            let capped = CFArrayGetCount(val.as_ptr()).clamp(0, MAX_CHILDREN_PER_NODE);
            let mut out = Vec::with_capacity(capped as usize);
            for i in 0..capped {
                let item = CFArrayGetValueAtIndex(val.as_ptr(), i);
                if let Some(owned) = CfOwned::retain(item) {
                    set_ax_timeout(owned.as_ax());
                    out.push(owned);
                }
            }
            out
        }
    }

    fn ax_pid(el: AXUIElementRef) -> Option<i32> {
        let mut pid: i32 = 0;
        let err = unsafe { AXUIElementGetPid(el, &mut pid) };
        if err == 0 && pid > 0 {
            Some(pid)
        } else {
            None
        }
    }

    fn ax_perform(el: AXUIElementRef, action: &str) -> i32 {
        let Some(key) = cf_string(action) else {
            return -1;
        };
        unsafe { AXUIElementPerformAction(el, key.as_ptr()) }
    }

    fn ax_set_bool(el: AXUIElementRef, attr: &str) -> i32 {
        let Some(key) = cf_string(attr) else {
            return -1;
        };
        unsafe { AXUIElementSetAttributeValue(el, key.as_ptr(), kCFBooleanTrue) }
    }

    fn ax_set_string(el: AXUIElementRef, attr: &str, text: &str) -> i32 {
        let Some(key) = cf_string(attr) else {
            return -1;
        };
        let Some(val) = cf_string(text) else {
            return -1;
        };
        unsafe { AXUIElementSetAttributeValue(el, key.as_ptr(), val.as_ptr()) }
    }

    pub fn main_display_rect() -> DisplayRect {
        let r = unsafe { CGDisplayBounds(CGMainDisplayID()) };
        DisplayRect {
            x: r.origin.x,
            y: r.origin.y,
            width: r.size.width,
            height: r.size.height,
        }
    }

    pub fn all_displays_union_rect() -> DisplayRect {
        let mut ids = [0u32; 16];
        let mut count: u32 = 0;
        let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
        if err == 0 && count > 0 {
            let rects: Vec<DisplayRect> = ids[..count.min(ids.len() as u32) as usize]
                .iter()
                .map(|&id| {
                    let r = unsafe { CGDisplayBounds(id) };
                    DisplayRect {
                        x: r.origin.x,
                        y: r.origin.y,
                        width: r.size.width,
                        height: r.size.height,
                    }
                })
                .collect();
            if let Some(union) = union_display_rects(&rects) {
                return union;
            }
        }
        main_display_rect()
    }

    /// Front-to-back window ownership check at `(x, y)` so we never click Zana's own windows
    /// even if AX hits time out or return no element. Skips Zana's click-through annotation
    /// overlay window so active drawings do not block clicking underlying apps.
    fn topmost_window_pid_at(x: f64, y: f64) -> Option<i32> {
        let raw = unsafe {
            CGWindowListCopyWindowInfo(
                K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
                0,
            )
        };
        let list = CfOwned::from_raw(raw as CFTypeRef)?;
        let k_bounds = cf_string("kCGWindowBounds")?;
        let k_alpha = cf_string("kCGWindowAlpha")?;
        let k_pid = cf_string("kCGWindowOwnerPID")?;
        let k_num = cf_string("kCGWindowNumber")?;
        let overlay_wn = OVERLAY_WINDOW_NUMBER.load(Ordering::Relaxed);
        unsafe {
            if CFGetTypeID(list.as_ptr()) != CFArrayGetTypeID() {
                return None;
            }
            let count = CFArrayGetCount(list.as_ptr());
            for i in 0..count {
                let item = CFArrayGetValueAtIndex(list.as_ptr(), i);
                if item.is_null() || CFGetTypeID(item) != CFDictionaryGetTypeID() {
                    continue;
                }
                let dict = item as CFDictionaryRef;
                if overlay_wn > 0 {
                    if let Some(wn) = cf_to_i32(CFDictionaryGetValue(dict, k_num.as_ptr())) {
                        if i64::from(wn) == overlay_wn {
                            continue;
                        }
                    }
                }
                if let Some(alpha) = cf_to_f64(CFDictionaryGetValue(dict, k_alpha.as_ptr())) {
                    if alpha <= 0.0 {
                        continue;
                    }
                }
                let bounds_ref = CFDictionaryGetValue(dict, k_bounds.as_ptr());
                if bounds_ref.is_null() || CFGetTypeID(bounds_ref) != CFDictionaryGetTypeID() {
                    continue;
                }
                let mut rect = CGRect::default();
                if CGRectMakeWithDictionaryRepresentation(bounds_ref as CFDictionaryRef, &mut rect)
                    == 0
                {
                    continue;
                }
                if x >= rect.origin.x
                    && x < rect.origin.x + rect.size.width
                    && y >= rect.origin.y
                    && y < rect.origin.y + rect.size.height
                {
                    return cf_to_i32(CFDictionaryGetValue(dict, k_pid.as_ptr()));
                }
            }
        }
        None
    }

    fn current_cursor_location() -> CGPoint {
        unsafe {
            let ev = CGEventCreate(std::ptr::null());
            if ev.is_null() {
                return CGPoint::default();
            }
            let pt = CGEventGetLocation(ev);
            CFRelease(ev as CFTypeRef);
            pt
        }
    }

    unsafe fn nsstring_to_rust(ns: id) -> Option<String> {
        if ns == nil {
            return None;
        }
        let ptr: *const c_char = msg_send![ns, UTF8String];
        if ptr.is_null() {
            return None;
        }
        CStr::from_ptr(ptr).to_str().ok().map(str::to_string)
    }

    #[derive(Debug, Clone)]
    struct RunningApp {
        pid: i32,
        name: String,
    }

    fn own_pid() -> i32 {
        std::process::id() as i32
    }

    fn resolve_target_app(requested: Option<&str>) -> Result<RunningApp, String> {
        let self_pid = own_pid();
        autoreleasepool(|| unsafe {
            let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
            if workspace == nil {
                return Err("Could not query running macOS applications".into());
            }

            if let Some(name) = requested.map(str::trim).filter(|s| !s.is_empty()) {
                let wanted = name.to_ascii_lowercase();
                let apps: id = msg_send![workspace, runningApplications];
                let count: usize = msg_send![apps, count];
                let mut partial_match: Option<RunningApp> = None;
                for i in 0..count {
                    let app: id = msg_send![apps, objectAtIndex: i];
                    let pid: i32 = msg_send![app, processIdentifier];
                    if pid <= 0 || pid == self_pid {
                        continue;
                    }
                    let loc_ns: id = msg_send![app, localizedName];
                    let bid_ns: id = msg_send![app, bundleIdentifier];
                    let loc = nsstring_to_rust(loc_ns).unwrap_or_default();
                    let bid = nsstring_to_rust(bid_ns).unwrap_or_default();
                    let loc_l = loc.to_ascii_lowercase();
                    let bid_l = bid.to_ascii_lowercase();
                    if loc_l == wanted || bid_l == wanted {
                        return Ok(RunningApp { pid, name: loc });
                    }
                    if partial_match.is_none()
                        && (loc_l.contains(&wanted) || bid_l.contains(&wanted))
                    {
                        partial_match = Some(RunningApp { pid, name: loc });
                    }
                }
                return partial_match
                    .ok_or_else(|| format!("No running application matched '{name}'."));
            }

            let front: id = msg_send![workspace, frontmostApplication];
            if front != nil {
                let pid: i32 = msg_send![front, processIdentifier];
                if pid > 0 && pid != self_pid {
                    let loc_ns: id = msg_send![front, localizedName];
                    return Ok(RunningApp {
                        pid,
                        name: nsstring_to_rust(loc_ns).unwrap_or_else(|| "unknown".into()),
                    });
                }
            }
            Err("No foreground application is active right now.".into())
        })
    }

    fn pid_is_running(pid: i32) -> bool {
        if pid <= 0 {
            return false;
        }
        unsafe { libc::kill(pid, 0) == 0 }
    }

    struct StoredEntry {
        element: UiElement,
        fingerprint: ElementFingerprint,
        ax_ref: CfOwned,
    }

    struct StoredTable {
        table_id: String,
        entries: HashMap<usize, StoredEntry>,
    }

    struct SnapshotStore {
        tables: VecDeque<StoredTable>,
    }

    impl SnapshotStore {
        fn new() -> Self {
            Self {
                tables: VecDeque::new(),
            }
        }

        fn insert(&mut self, table: StoredTable) {
            while self.tables.len() >= 2 {
                self.tables.pop_front();
            }
            self.tables.push_back(table);
        }

        fn lookup(
            &self,
            table_id: &str,
            element_id: usize,
        ) -> Option<(UiElement, ElementFingerprint, CfOwned)> {
            let table = self.tables.iter().rev().find(|t| t.table_id == table_id)?;
            let entry = table.entries.get(&element_id)?;
            Some((
                entry.element.clone(),
                entry.fingerprint.clone(),
                entry.ax_ref.clone(),
            ))
        }
    }

    static SNAPSHOT_STORE: OnceLock<Mutex<SnapshotStore>> = OnceLock::new();
    static TABLE_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn store() -> &'static Mutex<SnapshotStore> {
        SNAPSHOT_STORE.get_or_init(|| Mutex::new(SnapshotStore::new()))
    }

    fn layer_for_role(role: &str, subrole: Option<&str>) -> Option<&'static str> {
        if role == "AXMenu" {
            return Some("menu");
        }
        if role == "AXPopover" {
            return Some("popover");
        }
        if role == "AXSheet" || subrole == Some("AXSheet") {
            return Some("sheet");
        }
        if role == "AXDialog"
            || subrole == Some("AXDialog")
            || subrole == Some("AXSystemDialog")
            || subrole == Some("AXFloatingWindow")
        {
            return Some("dialog");
        }
        None
    }

    fn collect_dialog_summary(node: AXUIElementRef) -> Option<String> {
        set_ax_timeout(node);
        let mut parts = Vec::new();
        if let Some(t) = ax_string(node, "AXTitle").and_then(|s| clean_text(&s, 80)) {
            parts.push(t);
        }
        for child in ax_children(node, "AXChildren").into_iter().take(12) {
            let role = ax_string(child.as_ax(), "AXRole").unwrap_or_default();
            if role == "AXStaticText" {
                if let Some(v) = ax_string(child.as_ax(), "AXValue")
                    .or_else(|| ax_string(child.as_ax(), "AXTitle"))
                    .and_then(|s| clean_text(&s, 100))
                {
                    parts.push(v);
                }
            }
            if parts.len() >= 3 {
                break;
            }
        }
        if parts.is_empty() {
            None
        } else {
            clean_text(&parts.join(" — "), MAX_TEXT_CHARS)
        }
    }

    fn intersects_display(bounds: [f64; 4], display: DisplayRect) -> bool {
        let (x, y, w, h) = (bounds[0], bounds[1], bounds[2], bounds[3]);
        if w < 2.0 || h < 2.0 {
            return false;
        }
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        cx >= display.x
            && cx <= display.x + display.width
            && cy >= display.y
            && cy <= display.y + display.height
    }

    pub fn inspect_elements(app_name: Option<&str>, limit: usize) -> Result<UiTable, String> {
        if !unsafe { AXIsProcessTrusted() } {
            crate::onboarding::open_accessibility_settings();
            return Err("Accessibility permission is off. System Settings is open to Privacy & Security > Accessibility; allow Zana, then retry.".into());
        }

        let target = resolve_target_app(app_name)?;
        let app_ax =
            CfOwned::from_raw(unsafe { AXUIElementCreateApplication(target.pid) } as CFTypeRef)
                .ok_or_else(|| "Failed to create AX handle for application".to_string())?;
        set_ax_timeout(app_ax.as_ax());

        let display = all_displays_union_rect();
        let cap = limit.clamp(1, MAX_ELEMENT_LIMIT);
        let deadline = Instant::now() + MAX_WALK_DURATION;

        let front_window = ax_copy_attr(app_ax.as_ax(), "AXFocusedWindow")
            .or_else(|| ax_copy_attr(app_ax.as_ax(), "AXMainWindow"));
        if let Some(ref w) = front_window {
            set_ax_timeout(w.as_ax());
        }
        let window_title = front_window
            .as_ref()
            .and_then(|w| ax_string(w.as_ax(), "AXTitle"))
            .and_then(|s| clean_text(&s, 120))
            .unwrap_or_default();

        // Seed BFS with focused/main window first, then remaining windows (deduped via CFEqual), then menu bar.
        let mut queue: VecDeque<(CfOwned, usize, Option<String>, Option<String>)> = VecDeque::new();
        let mut visited = VisitedNodes::new();

        if let Some(ref w) = front_window {
            if visited.insert(w) {
                queue.push_back((w.clone(), 0, None, None));
            }
        }
        for w in ax_children(app_ax.as_ax(), "AXWindows").into_iter().take(6) {
            if visited.insert(&w) {
                queue.push_back((w, 0, None, None));
            }
        }
        if let Some(mb) = ax_copy_attr(app_ax.as_ax(), "AXMenuBar") {
            set_ax_timeout(mb.as_ax());
            if visited.insert(&mb) {
                queue.push_back((mb, 0, Some("menu".to_string()), None));
            }
        }

        let mut visited_nodes = 0usize;
        let mut raw_candidates: Vec<(UiElement, ElementFingerprint, CfOwned)> = Vec::new();
        let mut seen_boxes: HashSet<(String, i32, i32, i32, i32, String)> = HashSet::new();
        let mut truncated = false;

        while let Some((node, depth, inherited_layer, inherited_dialog)) = queue.pop_front() {
            if visited_nodes >= MAX_WALK_NODES || Instant::now() >= deadline {
                truncated = true;
                break;
            }
            visited_nodes += 1;
            set_ax_timeout(node.as_ax());

            let role = ax_string(node.as_ax(), "AXRole").unwrap_or_default();
            let subrole = ax_string(node.as_ax(), "AXSubrole");

            // Fail-closed password protection: never read or descend into secure fields.
            if is_secure_field(&role, subrole.as_deref()) {
                continue;
            }

            let layer = layer_for_role(&role, subrole.as_deref())
                .map(str::to_string)
                .or(inherited_layer);

            let dialog_text = if matches!(layer.as_deref(), Some("dialog" | "sheet"))
                && inherited_dialog.is_none()
            {
                collect_dialog_summary(node.as_ax())
            } else {
                inherited_dialog
            };

            if is_actionable_role(&role) {
                if let Some(bounds) = ax_bounds(node.as_ax()) {
                    if intersects_display(bounds, display) {
                        let title = ax_string(node.as_ax(), "AXTitle")
                            .and_then(|s| clean_text(&s, MAX_TEXT_CHARS));
                        let label = ax_string(node.as_ax(), "AXDescription")
                            .or_else(|| ax_string(node.as_ax(), "AXHelp"))
                            .and_then(|s| clean_text(&s, MAX_TEXT_CHARS));
                        let placeholder = ax_string(node.as_ax(), "AXPlaceholderValue")
                            .and_then(|s| clean_text(&s, MAX_TEXT_CHARS));
                        let role_desc = ax_string(node.as_ax(), "AXRoleDescription")
                            .and_then(|s| clean_text(&s, 80));

                        let linked_title = ax_linked_title(node.as_ax());

                        let sensitive = is_sensitive_field(
                            &role,
                            subrole.as_deref(),
                            &[
                                title.as_deref(),
                                label.as_deref(),
                                placeholder.as_deref(),
                                role_desc.as_deref(),
                                linked_title.as_deref(),
                            ],
                        );

                        let value = if !sensitive
                            && (is_text_input_role(&role)
                                || matches!(
                                    role.as_str(),
                                    "AXCheckBox"
                                        | "AXPopUpButton"
                                        | "AXSlider"
                                        | "AXSwitch"
                                        | "AXRadioButton"
                                )) {
                            ax_value_string(node.as_ax())
                                .and_then(|s| clean_text(&s, MAX_VALUE_CHARS))
                        } else {
                            None
                        };
                        let enabled = ax_bool(node.as_ax(), "AXEnabled").unwrap_or(true);

                        let dedupe_key = (
                            role.clone(),
                            bounds[0].round() as i32,
                            bounds[1].round() as i32,
                            bounds[2].round() as i32,
                            bounds[3].round() as i32,
                            title.clone().or_else(|| label.clone()).unwrap_or_default(),
                        );

                        if seen_boxes.insert(dedupe_key) {
                            let fp = ElementFingerprint::from_parts(
                                target.pid,
                                &role,
                                title.as_deref(),
                                label.as_deref(),
                                placeholder.as_deref(),
                                bounds,
                                enabled,
                            );
                            let el = UiElement {
                                id: 0,
                                role: role.clone(),
                                title,
                                label,
                                placeholder,
                                value,
                                enabled,
                                bounds,
                                layer: layer.clone(),
                                dialog_text: dialog_text.clone(),
                            };
                            raw_candidates.push((el, fp, node.clone()));
                            if raw_candidates.len() >= cap * 3 {
                                truncated = true;
                                break;
                            }
                        }
                    }
                }
            }

            if Instant::now() >= deadline {
                truncated = true;
                break;
            }

            if depth < MAX_WALK_DEPTH {
                let visible = ax_children(node.as_ax(), "AXVisibleChildren");
                let children = if visible.is_empty() {
                    ax_children(node.as_ax(), "AXChildren")
                } else {
                    visible
                };
                for child in children {
                    if visited.insert(&child) {
                        queue.push_back((child, depth + 1, layer.clone(), dialog_text.clone()));
                    }
                }
            }
        }

        // Sort: overlays first, then actionable enabled controls, then top-to-bottom left-to-right.
        raw_candidates.sort_by(|a, b| {
            element_priority(&a.0)
                .cmp(&element_priority(&b.0))
                .then_with(|| {
                    (a.0.bounds[1] / 16.0)
                        .round()
                        .partial_cmp(&(b.0.bounds[1] / 16.0).round())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| {
                    a.0.bounds[0]
                        .partial_cmp(&b.0.bounds[0])
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });

        if raw_candidates.len() > cap {
            truncated = true;
            raw_candidates.truncate(cap);
        }

        let table_id = format!("t-{}", TABLE_COUNTER.fetch_add(1, Ordering::Relaxed));
        let mut elements = Vec::with_capacity(raw_candidates.len());
        let mut stored_entries = HashMap::with_capacity(raw_candidates.len());

        for (idx, (mut el, fp, ax_ref)) in raw_candidates.into_iter().enumerate() {
            let id = idx + 1;
            el.id = id;
            stored_entries.insert(
                id,
                StoredEntry {
                    element: el.clone(),
                    fingerprint: fp,
                    ax_ref,
                },
            );
            elements.push(el);
        }

        if let Ok(mut guard) = store().lock() {
            guard.insert(StoredTable {
                table_id: table_id.clone(),
                entries: stored_entries,
            });
        }

        Ok(UiTable {
            table_id,
            app: target.name,
            pid: target.pid,
            window: window_title,
            display,
            elements,
            truncated,
        })
    }

    fn read_live_fingerprint(
        el: AXUIElementRef,
    ) -> Result<(ElementFingerprint, Option<String>), String> {
        set_ax_timeout(el);
        let pid = ax_pid(el).ok_or_else(|| "Target element is no longer valid.".to_string())?;
        if pid == own_pid() {
            return Err("Refusing to act on Zana's own UI.".into());
        }
        let role = ax_string(el, "AXRole")
            .ok_or_else(|| "Target element disappeared before acting.".to_string())?;
        let subrole = ax_string(el, "AXSubrole");
        if is_secure_field(&role, subrole.as_deref()) {
            return Err("Refusing to interact with a password or secure text field.".into());
        }
        let bounds = ax_bounds(el)
            .ok_or_else(|| "Target element no longer has screen bounds.".to_string())?;
        let title = ax_string(el, "AXTitle").and_then(|s| clean_text(&s, MAX_TEXT_CHARS));
        let label = ax_string(el, "AXDescription")
            .or_else(|| ax_string(el, "AXHelp"))
            .and_then(|s| clean_text(&s, MAX_TEXT_CHARS));
        let placeholder =
            ax_string(el, "AXPlaceholderValue").and_then(|s| clean_text(&s, MAX_TEXT_CHARS));
        let enabled = ax_bool(el, "AXEnabled").unwrap_or(true);
        let fp = ElementFingerprint::from_parts(
            pid,
            &role,
            title.as_deref(),
            label.as_deref(),
            placeholder.as_deref(),
            bounds,
            enabled,
        );
        Ok((fp, subrole))
    }

    fn post_mouse_click(x: f64, y: f64, right: bool, clicks: i64) -> Result<(), String> {
        let pt = CGPoint { x, y };
        unsafe {
            let move_ev = CGEventCreateMouseEvent(
                std::ptr::null(),
                K_CG_EVENT_MOUSE_MOVED,
                pt,
                K_CG_MOUSE_BUTTON_LEFT,
            );
            if move_ev.is_null() {
                return Err("Failed to create mouse move event".into());
            }
            CGEventPost(K_CG_HID_EVENT_TAP, move_ev);
            CFRelease(move_ev as CFTypeRef);
            std::thread::sleep(Duration::from_millis(15));

            let (down_type, up_type, button) = if right {
                (
                    K_CG_EVENT_RIGHT_MOUSE_DOWN,
                    K_CG_EVENT_RIGHT_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_RIGHT,
                )
            } else {
                (
                    K_CG_EVENT_LEFT_MOUSE_DOWN,
                    K_CG_EVENT_LEFT_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_LEFT,
                )
            };

            for click_num in 1..=clicks.max(1) {
                let down = CGEventCreateMouseEvent(std::ptr::null(), down_type, pt, button);
                let up = CGEventCreateMouseEvent(std::ptr::null(), up_type, pt, button);
                if down.is_null() || up.is_null() {
                    if !down.is_null() {
                        CFRelease(down as CFTypeRef);
                    }
                    if !up.is_null() {
                        CFRelease(up as CFTypeRef);
                    }
                    return Err("Failed to create mouse click event".into());
                }
                if click_num > 1 {
                    CGEventSetIntegerValueField(down, K_CG_MOUSE_EVENT_CLICK_STATE, click_num);
                    CGEventSetIntegerValueField(up, K_CG_MOUSE_EVENT_CLICK_STATE, click_num);
                }
                CGEventPost(K_CG_HID_EVENT_TAP, down);
                std::thread::sleep(Duration::from_millis(15));
                CGEventPost(K_CG_HID_EVENT_TAP, up);
                CFRelease(down as CFTypeRef);
                CFRelease(up as CFTypeRef);
                if click_num < clicks {
                    std::thread::sleep(Duration::from_millis(30));
                }
            }
        }
        Ok(())
    }

    fn post_mouse_move(x: f64, y: f64) -> Result<(), String> {
        let pt = CGPoint { x, y };
        unsafe {
            let ev = CGEventCreateMouseEvent(
                std::ptr::null(),
                K_CG_EVENT_MOUSE_MOVED,
                pt,
                K_CG_MOUSE_BUTTON_LEFT,
            );
            if ev.is_null() {
                return Err("Failed to create mouse move event".into());
            }
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev as CFTypeRef);
        }
        Ok(())
    }

    fn post_mouse_drag(x1: f64, y1: f64, x2: f64, y2: f64) -> Result<(), String> {
        let start = CGPoint { x: x1, y: y1 };
        let end = CGPoint { x: x2, y: y2 };
        unsafe {
            let mv = CGEventCreateMouseEvent(
                std::ptr::null(),
                K_CG_EVENT_MOUSE_MOVED,
                start,
                K_CG_MOUSE_BUTTON_LEFT,
            );
            let down = CGEventCreateMouseEvent(
                std::ptr::null(),
                K_CG_EVENT_LEFT_MOUSE_DOWN,
                start,
                K_CG_MOUSE_BUTTON_LEFT,
            );
            if mv.is_null() || down.is_null() {
                if !mv.is_null() {
                    CFRelease(mv as CFTypeRef);
                }
                if !down.is_null() {
                    CFRelease(down as CFTypeRef);
                }
                return Err("Failed to create mouse drag start events".into());
            }
            CGEventPost(K_CG_HID_EVENT_TAP, mv);
            CFRelease(mv as CFTypeRef);
            std::thread::sleep(Duration::from_millis(15));
            CGEventPost(K_CG_HID_EVENT_TAP, down);
            CFRelease(down as CFTypeRef);

            let steps = 10;
            for i in 1..=steps {
                let t = i as f64 / steps as f64;
                let pt = CGPoint {
                    x: x1 + (x2 - x1) * t,
                    y: y1 + (y2 - y1) * t,
                };
                let drag = CGEventCreateMouseEvent(
                    std::ptr::null(),
                    K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                    pt,
                    K_CG_MOUSE_BUTTON_LEFT,
                );
                if !drag.is_null() {
                    CGEventPost(K_CG_HID_EVENT_TAP, drag);
                    CFRelease(drag as CFTypeRef);
                }
                std::thread::sleep(Duration::from_millis(12));
            }

            let up = CGEventCreateMouseEvent(
                std::ptr::null(),
                K_CG_EVENT_LEFT_MOUSE_UP,
                end,
                K_CG_MOUSE_BUTTON_LEFT,
            );
            if !up.is_null() {
                CGEventPost(K_CG_HID_EVENT_TAP, up);
                CFRelease(up as CFTypeRef);
            }
        }
        Ok(())
    }

    fn post_scroll(x: Option<f64>, y: Option<f64>, dx: i32, dy: i32) -> Result<(), String> {
        if let (Some(gx), Some(gy)) = (x, y) {
            post_mouse_move(gx, gy)?;
            std::thread::sleep(Duration::from_millis(10));
        }
        // CoreGraphics positive wheel1 scrolls UP; our API uses positive dy = scroll DOWN.
        let wheel_y = dy.saturating_neg().clamp(-2000, 2000);
        let wheel_x = dx.saturating_neg().clamp(-2000, 2000);
        unsafe {
            let ev = CGEventCreateScrollWheelEvent2(
                std::ptr::null(),
                K_CG_SCROLL_EVENT_UNIT_PIXEL,
                2,
                wheel_y,
                wheel_x,
                0,
            );
            if ev.is_null() {
                return Err("Failed to create scroll event".into());
            }
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev as CFTypeRef);
        }
        Ok(())
    }

    fn paste_into_focused(text: &str) -> Result<(), String> {
        use arboard::Clipboard;
        let mut clipboard =
            Clipboard::new().map_err(|e| format!("Failed to access clipboard: {e}"))?;
        // ponytail: keeps text, or one image when there is no text. File lists and other clipboard types are
        // lost; arboard has no file-list API, so NSPasteboard item copy is the upgrade if that matters.
        let previous_text = clipboard.get_text().ok();
        let previous_image = if previous_text.is_none() {
            clipboard.get_image().ok()
        } else {
            None
        };
        clipboard
            .set_text(text)
            .map_err(|e| format!("Failed to set clipboard: {e}"))?;
        std::thread::sleep(Duration::from_millis(40));
        let pasted = std::process::Command::new("osascript")
            .args([
                "-e",
                r#"tell application "System Events" to keystroke "v" using command down"#,
            ])
            .output();
        std::thread::sleep(Duration::from_millis(100));
        // Never clear: with nothing saved, the pasted text stays rather than wiping what was there.
        if let Some(prev) = previous_text {
            let _ = clipboard.set_text(prev);
        } else if let Some(image) = previous_image {
            let _ = clipboard.set_image(image);
        }
        let output = pasted.map_err(|e| format!("Failed to paste via System Events: {e}"))?;
        if !output.status.success() {
            return Err(
                "Failed to paste text; check Automation permission for System Events.".into(),
            );
        }
        Ok(())
    }

    /// Before Cmd+V: keyboard focus must be the field just clicked (same app, its frame holds the
    /// click point) and must not be a secure or credential-looking field. Fails closed.
    fn focus_allows_paste(x: f64, y: f64, target_pid: i32) -> Result<(), String> {
        const UNKNOWN: &str = "Could not confirm the focused field is the target; not pasting.";
        let sys = CfOwned::from_raw(unsafe { AXUIElementCreateSystemWide() } as CFTypeRef)
            .ok_or_else(|| UNKNOWN.to_string())?;
        set_ax_timeout(sys.as_ax());
        let focused =
            ax_copy_attr(sys.as_ax(), "AXFocusedUIElement").ok_or_else(|| UNKNOWN.to_string())?;
        set_ax_timeout(focused.as_ax());
        let frame = ax_bounds(focused.as_ax()).ok_or_else(|| UNKNOWN.to_string())?;
        if ax_pid(focused.as_ax()) != Some(target_pid) || !point_in_frame(x, y, frame) {
            return Err(UNKNOWN.into());
        }
        if element_or_ancestor_is_sensitive(focused) {
            return Err("Refusing to paste into a password or credential field.".into());
        }
        Ok(())
    }

    /// Inspect whatever window and AX ancestor chain sit under `(x, y)` before clicking/dragging.
    fn inspect_point_safety(
        x: f64,
        y: f64,
        action: &str,
        confirmed: bool,
    ) -> Result<Option<String>, UiActionResult> {
        // 1. Window-list guard runs even if AX times out or returns no element.
        if topmost_window_pid_at(x, y) == Some(own_pid()) {
            return Err(UiActionResult::failed(
                "blocked",
                "Refusing to interact with Zana's own window.",
            ));
        }

        // No AX hit test means the control under the point is unknown: only an explicit confirmation may act.
        let unidentified = || -> Result<Option<String>, UiActionResult> {
            if confirmed {
                Ok(None)
            } else {
                Err(UiActionResult::confirm(
                    "Could not identify the control under this point; ask the user to confirm first.",
                    None,
                ))
            }
        };
        let Some(sys) = CfOwned::from_raw(unsafe { AXUIElementCreateSystemWide() } as CFTypeRef)
        else {
            return unidentified();
        };
        set_ax_timeout(sys.as_ax());
        let mut hit: AXUIElementRef = std::ptr::null_mut();
        let err =
            unsafe { AXUIElementCopyElementAtPosition(sys.as_ax(), x as f32, y as f32, &mut hit) };
        if err != 0 || hit.is_null() {
            return unidentified();
        }
        let leaf = CfOwned::from_raw(hit as CFTypeRef).unwrap();
        set_ax_timeout(leaf.as_ax());
        if ax_pid(leaf.as_ax()) == Some(own_pid()) {
            return Err(UiActionResult::failed(
                "blocked",
                "Refusing to interact with Zana's own window.",
            ));
        }

        // 2. Walk up to 6 AXParent levels: capture leaf AXStaticText AXValue, parent button/control
        //    labels, any ancestor password/sensitive field, and any enclosing AXDialog/AXSheet text.
        let mut effective_role = String::new();
        let mut collected_labels: Vec<String> = Vec::new();
        let mut dialog_text: Option<String> = None;
        let mut cur = Some(leaf);

        for depth in 0..6 {
            let Some(node) = cur else { break };
            set_ax_timeout(node.as_ax());
            let role = ax_string(node.as_ax(), "AXRole").unwrap_or_default();
            let subrole = ax_string(node.as_ax(), "AXSubrole");
            if is_secure_field(&role, subrole.as_deref()) {
                return Err(UiActionResult::failed(
                    "blocked",
                    "Refusing to interact with a password or secure text field.",
                ));
            }
            if depth == 0 || (!is_actionable_role(&effective_role) && is_actionable_role(&role)) {
                effective_role = role.clone();
            }

            if depth <= 2 || is_actionable_role(&role) {
                if let Some(t) =
                    ax_string(node.as_ax(), "AXTitle").and_then(|s| clean_text(&s, MAX_TEXT_CHARS))
                {
                    collected_labels.push(t);
                }
                if let Some(d) = ax_string(node.as_ax(), "AXDescription")
                    .or_else(|| ax_string(node.as_ax(), "AXHelp"))
                    .and_then(|s| clean_text(&s, MAX_TEXT_CHARS))
                {
                    collected_labels.push(d);
                }
                if let Some(p) = ax_string(node.as_ax(), "AXPlaceholderValue")
                    .and_then(|s| clean_text(&s, MAX_TEXT_CHARS))
                {
                    collected_labels.push(p);
                }
                // Static text inside a button often holds the button caption in AXValue.
                if depth == 0 && role == "AXStaticText" {
                    if let Some(v) = ax_string(node.as_ax(), "AXValue")
                        .and_then(|s| clean_text(&s, MAX_TEXT_CHARS))
                    {
                        collected_labels.push(v);
                    }
                }
            }

            if dialog_text.is_none()
                && matches!(
                    layer_for_role(&role, subrole.as_deref()),
                    Some("dialog" | "sheet")
                )
            {
                dialog_text = collect_dialog_summary(node.as_ax());
            }

            if role == "AXApplication" || role == "AXWindow" {
                break;
            }
            cur = ax_copy_attr(node.as_ax(), "AXParent");
        }

        // Deduplicate labels while preserving order.
        let mut seen = HashSet::new();
        let unique_labels: Vec<String> = collected_labels
            .into_iter()
            .filter(|s| seen.insert(s.to_ascii_lowercase()))
            .collect();
        let label_refs: Vec<Option<&str>> =
            unique_labels.iter().map(|s| Some(s.as_str())).collect();

        let target_label = if unique_labels.is_empty() {
            let short = effective_role.strip_prefix("AX").unwrap_or(&effective_role);
            if short.is_empty() {
                None
            } else {
                Some(short.to_string())
            }
        } else {
            Some(unique_labels.join(" "))
        };

        if !confirmed {
            if let Some(reason) =
                risky_target_reason(&effective_role, &label_refs, dialog_text.as_deref(), action)
            {
                return Err(UiActionResult::confirm(reason, target_label));
            }
        }
        Ok(target_label)
    }

    pub fn act_element(
        table_id: &str,
        element_id: usize,
        action: &str,
        text: Option<&str>,
        confirmed: bool,
    ) -> Result<UiActionResult, String> {
        if !unsafe { AXIsProcessTrusted() } {
            crate::onboarding::open_accessibility_settings();
            return Err("Accessibility permission is off. Allow Zana in System Settings > Privacy & Security > Accessibility, then retry.".into());
        }

        let action = action.trim().to_ascii_lowercase();
        if !matches!(action.as_str(), "press" | "focus" | "type" | "click") {
            return Err(format!(
                "Unsupported action '{action}'. Use press, focus, type, or click."
            ));
        }

        let looked_up = store()
            .lock()
            .map_err(|_| "UI snapshot store lock failed".to_string())?
            .lookup(table_id, element_id);

        let Some((el, expected_fp, ax_ref)) = looked_up else {
            return Ok(UiActionResult::stale(format!(
                "Element #{element_id} from table '{table_id}' is no longer cached; call inspect_ui again."
            )));
        };

        if !pid_is_running(expected_fp.pid) {
            return Ok(UiActionResult::stale(
                "Target application is no longer running; call inspect_ui again.",
            ));
        }

        let (live_fp, _subrole) = match read_live_fingerprint(ax_ref.as_ax()) {
            Ok(v) => v,
            Err(why) => return Ok(UiActionResult::stale(why)),
        };

        if let Err(why) = verify_fingerprint(&expected_fp, &live_fp) {
            return Ok(UiActionResult::stale(why));
        }

        let target_desc = Some(describe_element(&el));
        if !confirmed {
            if let Some(reason) = risky_target_reason(
                &el.role,
                &[
                    el.title.as_deref(),
                    el.label.as_deref(),
                    el.placeholder.as_deref(),
                ],
                el.dialog_text.as_deref(),
                &action,
            ) {
                return Ok(UiActionResult::confirm(reason, target_desc));
            }
        }

        let cx = live_fp.bounds[0] + live_fp.bounds[2] * 0.5;
        let cy = live_fp.bounds[1] + live_fp.bounds[3] * 0.5;

        match action.as_str() {
            "press" => {
                if ax_perform(ax_ref.as_ax(), "AXPress") == 0 {
                    return Ok(UiActionResult::success(
                        "ax-press",
                        format!("Pressed {} in the background.", describe_element(&el)),
                        target_desc,
                    ));
                }
                if let Err(blocked) = inspect_point_safety(cx, cy, "click", confirmed) {
                    return Ok(blocked);
                }
                post_mouse_click(cx, cy, false, 1)?;
                Ok(UiActionResult::success(
                    "cgevent-click",
                    format!("Clicked {}.", describe_element(&el)),
                    target_desc,
                ))
            }
            "focus" => {
                if ax_set_bool(ax_ref.as_ax(), "AXFocused") == 0 {
                    Ok(UiActionResult::success(
                        "ax-focus",
                        format!("Focused {}.", describe_element(&el)),
                        target_desc,
                    ))
                } else {
                    Ok(UiActionResult::failed(
                        "ax-focus",
                        format!("Could not focus {}.", describe_element(&el)),
                    ))
                }
            }
            "click" => {
                if let Err(blocked) = inspect_point_safety(cx, cy, "click", confirmed) {
                    return Ok(blocked);
                }
                post_mouse_click(cx, cy, false, 1)?;
                Ok(UiActionResult::success(
                    "cgevent-click",
                    format!("Clicked {}.", describe_element(&el)),
                    target_desc,
                ))
            }
            "type" => {
                let text = text.unwrap_or("");
                if text.is_empty() {
                    return Err("text is required for action 'type'.".into());
                }
                let _ = ax_set_bool(ax_ref.as_ax(), "AXFocused");
                if ax_set_string(ax_ref.as_ax(), "AXValue", text) == 0 {
                    std::thread::sleep(Duration::from_millis(60));
                    if ax_string(ax_ref.as_ax(), "AXValue").as_deref() == Some(text) {
                        return Ok(UiActionResult::success(
                            "ax-value",
                            format!("Typed into {} in the background.", describe_element(&el)),
                            target_desc,
                        ));
                    }
                }
                if let Err(blocked) = inspect_point_safety(cx, cy, "type", confirmed) {
                    return Ok(blocked);
                }
                post_mouse_click(cx, cy, false, 1)?;
                std::thread::sleep(Duration::from_millis(40));
                if let Err(why) = focus_allows_paste(cx, cy, live_fp.pid) {
                    return Ok(UiActionResult::failed("blocked", why));
                }
                paste_into_focused(text)?;
                Ok(UiActionResult::success(
                    "click-paste",
                    format!("Focused and pasted text into {}.", describe_element(&el)),
                    target_desc,
                ))
            }
            _ => unreachable!(),
        }
    }

    pub fn mouse_action(req: &MouseActionRequest) -> Result<UiActionResult, String> {
        if !unsafe { AXIsProcessTrusted() } {
            crate::onboarding::open_accessibility_settings();
            return Err("Accessibility permission is off. Allow Zana in System Settings > Privacy & Security > Accessibility, then retry.".into());
        }

        let main_display = main_display_rect();
        let all_displays = all_displays_union_rect();
        let resolve_pt = |ox: Option<f64>, oy: Option<f64>| -> Result<(f64, f64), String> {
            let (Some(x), Some(y)) = (ox, oy) else {
                return Err("Both x and y coordinates are required.".into());
            };
            if req.norm {
                map_norm1000_to_display(x, y, main_display)
            } else {
                clamp_to_display(x, y, all_displays)
            }
        };

        let action = req.action.trim().to_ascii_lowercase();
        match action.as_str() {
            "click" | "double_click" | "right_click" => {
                let (gx, gy) = resolve_pt(req.x, req.y)?;
                let target = match inspect_point_safety(gx, gy, &action, req.confirmed) {
                    Ok(t) => t,
                    Err(blocked) => return Ok(blocked),
                };
                let (right, clicks) = match action.as_str() {
                    "double_click" => (false, 2),
                    "right_click" => (true, 1),
                    _ => (false, 1),
                };
                post_mouse_click(gx, gy, right, clicks)?;
                Ok(UiActionResult::success(
                    "cgevent-mouse",
                    format!("Performed {action} at ({:.0}, {:.0}).", gx, gy),
                    target,
                ))
            }
            "move" => {
                let (gx, gy) = resolve_pt(req.x, req.y)?;
                post_mouse_move(gx, gy)?;
                Ok(UiActionResult::success(
                    "cgevent-move",
                    format!("Moved pointer to ({:.0}, {:.0}).", gx, gy),
                    None,
                ))
            }
            "drag" => {
                let (x1, y1) = resolve_pt(req.x, req.y)?;
                let (x2, y2) = resolve_pt(req.x2, req.y2)?;
                if let Err(blocked) = inspect_point_safety(x1, y1, "drag", req.confirmed) {
                    return Ok(blocked);
                }
                if let Err(blocked) = inspect_point_safety(x2, y2, "drag", req.confirmed) {
                    return Ok(blocked);
                }
                post_mouse_drag(x1, y1, x2, y2)?;
                Ok(UiActionResult::success(
                    "cgevent-drag",
                    format!("Dragged from ({:.0}, {:.0}) to ({:.0}, {:.0}).", x1, y1, x2, y2),
                    None,
                ))
            }
            "scroll" => {
                let pt = match (req.x, req.y) {
                    (Some(x), Some(y)) => {
                        let (gx, gy) = resolve_pt(Some(x), Some(y))?;
                        (Some(gx), Some(gy))
                    }
                    _ => {
                        let cur = current_cursor_location();
                        (Some(cur.x), Some(cur.y))
                    }
                };
                let dy = if req.dx == 0 && req.dy == 0 { 320 } else { req.dy };
                post_scroll(pt.0, pt.1, req.dx, dy)?;
                Ok(UiActionResult::success(
                    "cgevent-scroll",
                    format!("Scrolled by ({}, {}).", req.dx, dy),
                    None,
                ))
            }
            _ => Err(format!(
                "Unsupported mouse action '{action}'. Use click, double_click, right_click, move, drag, or scroll."
            )),
        }
    }

    /// Fail-closed check: true when macOS Secure Event Input is active, when the focused UI element
    /// (or an immediate ancestor / linked AXTitleUIElement) is a password or credential field, or when
    /// the focused element cannot be read, so automatic turn screenshots pause instead of capturing secrets.
    fn focused_field_is_sensitive() -> bool {
        if unsafe { IsSecureEventInputEnabled() } {
            return true;
        }
        if !unsafe { AXIsProcessTrusted() } {
            return false;
        }
        let Some(sys) = CfOwned::from_raw(unsafe { AXUIElementCreateSystemWide() } as CFTypeRef)
        else {
            return true;
        };
        set_ax_timeout(sys.as_ax());
        let Some(focused) = ax_copy_attr(sys.as_ax(), "AXFocusedUIElement") else {
            return true;
        };
        element_or_ancestor_is_sensitive(focused)
    }

    /// True when `start` or one of its three nearest ancestors is a secure or credential-looking field.
    fn element_or_ancestor_is_sensitive(start: CfOwned) -> bool {
        let mut cur = Some(start);
        for _ in 0..3 {
            let Some(node) = cur else { break };
            set_ax_timeout(node.as_ax());
            let role = ax_string(node.as_ax(), "AXRole").unwrap_or_default();
            let subrole = ax_string(node.as_ax(), "AXSubrole");
            let title = ax_string(node.as_ax(), "AXTitle");
            let label = ax_string(node.as_ax(), "AXDescription")
                .or_else(|| ax_string(node.as_ax(), "AXHelp"));
            let placeholder = ax_string(node.as_ax(), "AXPlaceholderValue");
            let role_desc = ax_string(node.as_ax(), "AXRoleDescription");
            let linked_title = ax_linked_title(node.as_ax());
            if is_sensitive_field(
                &role,
                subrole.as_deref(),
                &[
                    title.as_deref(),
                    label.as_deref(),
                    placeholder.as_deref(),
                    role_desc.as_deref(),
                    linked_title.as_deref(),
                ],
            ) {
                return true;
            }
            if role == "AXWindow" || role == "AXApplication" {
                break;
            }
            cur = ax_copy_attr(node.as_ax(), "AXParent");
        }
        false
    }

    pub fn ui_screenshot(conversation_id: &str, silent: bool) -> Result<UiScreenshot, String> {
        let display = main_display_rect();
        if silent && !unsafe { AXIsProcessTrusted() } {
            return Ok(UiScreenshot {
                path: String::new(),
                image_width: 0,
                image_height: 0,
                display,
                paused: true,
                skipped: false,
                reason: Some(
                    "Accessibility permission is off; cannot check for password fields".into(),
                ),
            });
        }
        if focused_field_is_sensitive() {
            return Ok(UiScreenshot {
                path: String::new(),
                image_width: 0,
                image_height: 0,
                display,
                paused: true,
                skipped: false,
                reason: Some("password or credential field is focused".into()),
            });
        }
        if !crate::onboarding::check_screen_recording() {
            if silent {
                return Ok(UiScreenshot {
                    path: String::new(),
                    image_width: 0,
                    image_height: 0,
                    display,
                    paused: false,
                    skipped: true,
                    reason: Some("Screen Recording permission is off".into()),
                });
            }
            crate::onboarding::open_screen_recording_settings();
            return Err("Screen Recording permission is off. System Settings is open to Privacy & Security > Screen Recording; allow Zana, then retry.".into());
        }
        if conversation_id.len() != 32
            || !conversation_id
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err("Invalid conversation id".into());
        }
        let seq = SCREENSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = crate::voicebot::home_dir().join(format!("screen-{conversation_id}-{seq}.jpg"));
        // `-m` captures the main display only so 0..1000 coordinates align 1:1 with CGMainDisplayID().
        let ok = std::process::Command::new("/usr/sbin/screencapture")
            .args(["-x", "-m", "-t", "jpg"])
            .arg(&path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok || !path.is_file() {
            let _ = std::fs::remove_file(&path);
            return Err("Screen capture failed. Check Screen Recording permission in System Settings, then retry.".into());
        }
        let _ = std::process::Command::new("/usr/bin/sips")
            .args(["-Z", "1280"])
            .arg(&path)
            .output();
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                return Err(format!("Failed to read captured screenshot: {e}"));
            }
        };
        let Some((image_width, image_height)) = jpeg_dimensions(&bytes) else {
            let _ = std::fs::remove_file(&path);
            return Err("Could not read screenshot image dimensions.".into());
        };
        Ok(UiScreenshot {
            path: path.display().to_string(),
            image_width,
            image_height,
            display,
            paused: false,
            skipped: false,
            reason: None,
        })
    }

    pub fn lookup_element_bounds(
        table_id: &str,
        element_id: usize,
    ) -> Result<([f64; 4], String), String> {
        let looked_up = store()
            .lock()
            .map_err(|_| "UI snapshot store lock failed".to_string())?
            .lookup(table_id, element_id);
        let Some((el, fp, ax_ref)) = looked_up else {
            return Err(format!(
                "Element #{element_id} from table '{table_id}' is no longer cached; call inspect_ui again or pass x and y coordinates."
            ));
        };
        if !pid_is_running(fp.pid) {
            return Err(
                "Target application is no longer running; call inspect_ui again or pass x and y coordinates."
                    .into(),
            );
        }
        set_ax_timeout(ax_ref.as_ax());
        let Some(bounds) = ax_bounds(ax_ref.as_ax()) else {
            return Err(
                "Target element is no longer visible; call inspect_ui again or pass x and y coordinates."
                    .into(),
            );
        };
        Ok((bounds, describe_element(&el)))
    }
}

#[cfg(target_os = "macos")]
pub use mac::{
    act_element, all_displays_union_rect, inspect_elements, lookup_element_bounds,
    main_display_rect, mouse_action, ui_screenshot,
};

#[cfg(not(target_os = "macos"))]
pub fn lookup_element_bounds(
    _table_id: &str,
    _element_id: usize,
) -> Result<([f64; 4], String), String> {
    Err("UI inspection runs on macOS only".into())
}

#[cfg(not(target_os = "macos"))]
pub fn inspect_elements(_app_name: Option<&str>, _limit: usize) -> Result<UiTable, String> {
    Err("UI inspection runs on macOS only".into())
}

#[cfg(not(target_os = "macos"))]
pub fn act_element(
    _table_id: &str,
    _element_id: usize,
    _action: &str,
    _text: Option<&str>,
    _confirmed: bool,
) -> Result<UiActionResult, String> {
    Err("UI actions run on macOS only".into())
}

#[cfg(not(target_os = "macos"))]
pub fn mouse_action(_req: &MouseActionRequest) -> Result<UiActionResult, String> {
    Err("Mouse actions run on macOS only".into())
}

#[cfg(not(target_os = "macos"))]
pub fn ui_screenshot(_conversation_id: &str, _silent: bool) -> Result<UiScreenshot, String> {
    Err("UI screenshot runs on macOS only".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_and_sensitive_field_detection_is_fail_closed() {
        assert!(is_secure_field("AXSecureTextField", None));
        assert!(is_secure_field("AXTextField", Some("AXSecureTextField")));
        assert!(is_secure_field("AXTextField", Some("password")));
        assert!(!is_secure_field("AXTextField", None));
        assert!(!is_secure_field("AXButton", Some("AXCloseButton")));

        assert!(is_sensitive_field("AXTextField", None, &[Some("API Key")]));
        assert!(is_sensitive_field("AXTextField", None, &[Some("Card CVV")]));
        assert!(is_sensitive_field(
            "AXTextField",
            None,
            &[Some("Enter 2FA OTP")]
        ));
        assert!(is_sensitive_field("AXTextField", None, &[Some("Pаssword")])); // Cyrillic а
        assert!(!is_sensitive_field(
            "AXSearchField",
            None,
            &[Some("Search messages")]
        ));
    }

    #[test]
    fn clean_text_strips_invisible_format_chars_and_caps_length() {
        assert_eq!(
            clean_text("  Se\u{200b}nd\n  now  ", 40),
            Some("Send now".into())
        );
        assert_eq!(clean_text("   \t\n ", 40), None);
        assert_eq!(clean_text("abcdef", 3), Some("abc".into()));
    }

    #[test]
    fn risky_target_blocks_irreversible_homoglyphs_and_allows_cancel() {
        assert!(risky_target_reason("AXButton", &[Some("Delete"), None], None, "press").is_some());
        assert!(
            risky_target_reason("AXButton", &[Some("Se\u{200b}nd"), None], None, "press").is_some()
        );
        // Cyrillic е homoglyph and Latin diacritics must still trigger confirmation.
        assert!(risky_target_reason("AXButton", &[Some("S\u{0435}nd")], None, "press").is_some());
        assert!(risky_target_reason("AXButton", &[Some("Délété")], None, "click").is_some());
        assert!(
            risky_target_reason("AXButton", &[Some("Pay $49.00"), None], None, "click").is_some()
        );
        assert!(
            risky_target_reason("AXButton", &[Some("Sign Out"), None], None, "press").is_some()
        );
        assert!(risky_target_reason(
            "AXButton",
            &[Some("OK")],
            Some("Delete 3 messages permanently?"),
            "press"
        )
        .is_some());
        assert!(risky_target_reason(
            "AXButton",
            &[Some("Cancel")],
            Some("Delete 3 messages permanently?"),
            "press"
        )
        .is_none());
        assert!(risky_target_reason("AXButton", &[Some("Search")], None, "press").is_none());
        assert!(risky_target_reason("AXButton", &[Some("Delete")], None, "focus").is_none());
        assert!(
            risky_target_reason("AXSearchField", &[Some("Search mail")], None, "type").is_none()
        );
        assert!(risky_target_reason("AXTextField", &[Some("Card CVV")], None, "type").is_some());
    }

    #[test]
    fn multi_display_union_and_norm1000_map_accurately() {
        let union = union_display_rects(&[
            DisplayRect {
                x: -1920.0,
                y: 0.0,
                width: 1920.0,
                height: 1080.0,
            },
            DisplayRect {
                x: 0.0,
                y: 0.0,
                width: 1800.0,
                height: 1169.0,
            },
        ])
        .unwrap();
        assert_eq!(
            union,
            DisplayRect {
                x: -1920.0,
                y: 0.0,
                width: 3720.0,
                height: 1169.0
            }
        );

        let display = DisplayRect {
            x: 100.0,
            y: 50.0,
            width: 1800.0,
            height: 1000.0,
        };
        assert_eq!(
            map_norm1000_to_display(0.0, 0.0, display).unwrap(),
            (100.0, 50.0)
        );
        let (xm, ym) = map_norm1000_to_display(500.0, 500.0, display).unwrap();
        assert!((xm - 999.5).abs() < 0.01);
        assert!((ym - 549.5).abs() < 0.01);
        assert_eq!(
            map_norm1000_to_display(1500.0, -50.0, display).unwrap(),
            (1899.0, 50.0)
        );
        assert!(map_norm1000_to_display(f64::NAN, 10.0, display).is_err());
    }

    #[test]
    fn fingerprint_verification_catches_stale_targets() {
        let base = ElementFingerprint::from_parts(
            42,
            "AXButton",
            Some("Compose"),
            None,
            None,
            [100.0, 200.0, 80.0, 30.0],
            true,
        );
        let slightly_shifted = ElementFingerprint::from_parts(
            42,
            "AXButton",
            Some("Compose"),
            None,
            None,
            [105.0, 205.0, 80.0, 30.0],
            true,
        );
        assert!(verify_fingerprint(&base, &slightly_shifted).is_ok());

        let diff_role = ElementFingerprint {
            role: "AXLink".into(),
            ..base.clone()
        };
        assert!(verify_fingerprint(&base, &diff_role).is_err());

        let diff_label = ElementFingerprint::from_parts(
            42,
            "AXButton",
            Some("Delete"),
            None,
            None,
            [100.0, 200.0, 80.0, 30.0],
            true,
        );
        assert!(verify_fingerprint(&base, &diff_label).is_err());

        let moved = ElementFingerprint::from_parts(
            42,
            "AXButton",
            Some("Compose"),
            None,
            None,
            [300.0, 200.0, 80.0, 30.0],
            true,
        );
        assert!(verify_fingerprint(&base, &moved).is_err());

        let disabled = ElementFingerprint {
            enabled: false,
            ..base.clone()
        };
        assert!(verify_fingerprint(&base, &disabled).is_err());
    }

    #[test]
    fn paste_guard_frame_check_needs_the_click_point_inside_the_focused_frame() {
        let frame = [100.0, 200.0, 50.0, 20.0];
        assert!(point_in_frame(125.0, 210.0, frame));
        assert!(point_in_frame(100.0, 200.0, frame));
        assert!(!point_in_frame(99.0, 210.0, frame));
        assert!(!point_in_frame(125.0, 221.0, frame));
    }

    #[test]
    fn jpeg_dimensions_parses_minimal_sof0_header() {
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x03, 0x84, 0x06, 0x40, 0x01, 0x01, 0x11,
            0x00, 0xFF, 0xD9,
        ];
        assert_eq!(jpeg_dimensions(&jpeg), Some((1600, 900)));
        assert_eq!(jpeg_dimensions(&[0x00, 0x01]), None);
    }

    #[test]
    fn overlay_color_and_text_sanitization_are_strict() {
        assert_eq!(resolve_overlay_color(Some("green"), "circle"), "#34D399");
        assert_eq!(resolve_overlay_color(Some("#aabbcc"), "box"), "#AABBCC");
        assert_eq!(resolve_overlay_color(None, "highlight"), "#FBBF24");
        // CSS injection attempts fall back safely to the default hex color.
        assert_eq!(
            resolve_overlay_color(Some("red; background:url(x)"), "circle"),
            "#38BDF8"
        );

        assert_eq!(
            clean_overlay_text("Line 1\nLine 2\u{200b}\n\n\nLine 3", 80, true),
            Some("Line 1\nLine 2\n\nLine 3".into())
        );
        assert_eq!(
            clean_overlay_text("Single\nLine", 80, false),
            Some("Single Line".into())
        );
    }

    #[test]
    fn overlay_store_handles_shapes_anchoring_expiry_and_clear() {
        let display = DisplayRect {
            x: 0.0,
            y: 0.0,
            width: 1800.0,
            height: 1000.0,
        };
        let mut store = OverlayStore::new();
        let t0 = Instant::now();

        let circle_req = OverlayRequest {
            shape: "circle".into(),
            x: Some(500.0),
            y: Some(250.0),
            width: None,
            height: None,
            x2: None,
            y2: None,
            radius: Some(40.0),
            text: Some("Click Save".into()),
            color: Some("green".into()),
            table_id: None,
            element_id: None,
            step: None,
            replace: false,
            duration_seconds: Some(10),
        };
        let (upd, res, wait) = store.apply(&circle_req, display, None, t0).unwrap();
        assert!(res.ok && !res.cleared && res.active_count == 1);
        assert_eq!(upd.items[0].shape, "circle");
        assert!((upd.items[0].x - 0.5).abs() < 1e-6);
        assert!((upd.items[0].y - 0.25).abs() < 1e-6);
        assert_eq!(upd.items[0].color, "#34D399");
        assert_eq!(wait, Some(Duration::from_secs(10)));

        // Anchored note beside an AX element computes a connector target.
        let note_req = OverlayRequest {
            shape: "note".into(),
            x: None,
            y: None,
            width: None,
            height: None,
            x2: None,
            y2: None,
            radius: None,
            text: Some("Use this button".into()),
            color: None,
            table_id: Some("t-1".into()),
            element_id: Some(3),
            step: None,
            replace: false,
            duration_seconds: Some(20),
        };
        let (upd2, res2, _) = store
            .apply(
                &note_req,
                display,
                Some(([180.0, 200.0, 180.0, 40.0], "#3 Button 'Save'".into())),
                t0 + Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(res2.active_count, 2);
        assert!(upd2.items[1].anchored);
        assert!(upd2.items[1].x2.is_some() && upd2.items[1].y2.is_some());

        // Secondary-display element fails cleanly.
        assert!(store
            .apply(
                &note_req,
                display,
                Some(([-1000.0, 100.0, 100.0, 40.0], "#9 Button".into())),
                t0 + Duration::from_secs(1),
            )
            .is_err());

        // Early prune returns (None, Some(remaining)) so callers keep sleeping instead of stranding items.
        let (no_change, still_waiting) = store.prune_expired(t0 + Duration::from_secs(5));
        assert!(no_change.is_none() && still_waiting.is_some());

        // Expiry prunes only the expired circle first.
        let (pruned_upd, next_wait) = store.prune_expired(t0 + Duration::from_secs(11));
        let pruned_upd = pruned_upd.unwrap();
        assert_eq!(pruned_upd.items.len(), 1);
        assert_eq!(pruned_upd.items[0].shape, "note");
        assert!(next_wait.is_some());

        // Second unpositioned note stacks vertically instead of overlapping the first.
        let unpos_note = OverlayRequest {
            shape: "note".into(),
            x: None,
            y: None,
            width: None,
            height: None,
            x2: None,
            y2: None,
            radius: None,
            text: Some("First note".into()),
            color: None,
            table_id: None,
            element_id: None,
            step: None,
            replace: false,
            duration_seconds: Some(20),
        };
        let (u_a, _, _) = store
            .apply(&unpos_note, display, None, t0 + Duration::from_secs(11))
            .unwrap();
        let (u_b, _, _) = store
            .apply(&unpos_note, display, None, t0 + Duration::from_secs(11))
            .unwrap();
        let y_a = u_a.items.last().unwrap().y;
        let y_b = u_b.items.last().unwrap().y;
        assert!(y_b > y_a + 0.1, "stacked note should offset vertically");

        // Clear removes everything.
        let clear_req = OverlayRequest {
            shape: "clear".into(),
            x: None,
            y: None,
            width: None,
            height: None,
            x2: None,
            y2: None,
            radius: None,
            text: None,
            color: None,
            table_id: None,
            element_id: None,
            step: None,
            replace: false,
            duration_seconds: None,
        };
        let (upd3, res3, wait3) = store
            .apply(&clear_req, display, None, t0 + Duration::from_secs(12))
            .unwrap();
        assert!(res3.cleared && upd3.items.is_empty() && wait3.is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_display_bounds_are_positive() {
        let d = main_display_rect();
        let u = all_displays_union_rect();
        assert!(d.width > 0.0 && d.height > 0.0);
        assert!(u.width >= d.width && u.height >= d.height);
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires macOS Accessibility permission on the test host"]
    fn live_inspect_finder_returns_real_elements() {
        let table = inspect_elements(Some("Finder"), 25).expect("inspect_elements(Finder) failed");
        println!(
            "LIVE AX TABLE: app={} pid={} table_id={} elements={} display={}x{}",
            table.app,
            table.pid,
            table.table_id,
            table.elements.len(),
            table.display.width,
            table.display.height
        );
        for el in table.elements.iter().take(8) {
            println!("  {}", describe_element(el));
        }
        assert_eq!(table.app, "Finder");
        assert!(
            !table.elements.is_empty(),
            "expected at least one Finder AX element"
        );
        let stale = act_element("t-missing", 1, "focus", None, false).unwrap();
        assert!(stale.stale_target);
    }
}
