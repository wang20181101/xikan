#![windows_subsystem = "windows"]

mod audio;
mod config;
mod dxgi_capture;
mod fast_capture;
mod screen_capture;
mod screen_off;
mod settings;
mod vdd_edid;
mod win;
mod window_capture;

use audio::AudioState;
use screen_capture::ScreenCapture;
use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use futures_util::{StreamExt, stream};
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::{BroadcastStream, ReceiverStream};

pub const VERSION: &str = "v4.6.5-xikan";

#[derive(Clone, Copy)]
struct QualityProfile {
    level: u32,
    key: &'static str,
    label: &'static str,
    hint: &'static str,
    max_width: u32,
    quality: u8,
    interval_ms: u32,
}

// 三档画质：只依赖 Windows 自带的 DXGI/GDI 抓屏与 CPU JPEG 编码，
// 不绑定 CPU/GPU 品牌；低配机器或 GDI 回退时可用“流畅”档。
const QUALITY_PROFILES: [QualityProfile; 3] = [
    QualityProfile {
        level: 0,
        key: "smooth",
        label: "流畅",
        hint: "960宽 · 12帧",
        max_width: 960,
        quality: 50,
        interval_ms: 83,
    },
    QualityProfile {
        level: 1,
        key: "standard",
        label: "标准",
        hint: "1440宽 · 20帧",
        max_width: 1440,
        quality: 68,
        interval_ms: 50,
    },
    QualityProfile {
        level: 2,
        key: "hd",
        label: "高清",
        hint: "1920宽 · 15帧",
        max_width: 1920,
        quality: 84,
        interval_ms: 67,
    },
];

fn profile_index(level: u32) -> usize {
    level.min(QUALITY_PROFILES.len() as u32 - 1) as usize
}

fn apply_profile(state: &AppState, level: u32) {
    let idx = profile_index(level);
    let p = QUALITY_PROFILES[idx];
    state.profile_level.store(p.level, Ordering::Relaxed);
    state.max_width.store(p.max_width, Ordering::Relaxed);
    state.quality.store(p.quality as u32, Ordering::Relaxed);
    state.interval_ms.store(p.interval_ms, Ordering::Relaxed);
}

#[derive(Clone)]
struct Frame {
    data: Arc<Vec<u8>>,
    tick: u64,
}

struct RawFrame {
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
    image: Vec<u8>,
}

struct AppState {
    screen: RwLock<Option<Arc<Frame>>>,
    doubao: RwLock<Option<Arc<Frame>>>,
    raw: RwLock<Option<Arc<RawFrame>>>,
    doubao_title: RwLock<String>,
    doubao_rect: RwLock<String>,
    screen_size: RwLock<String>,
    tx_screen: broadcast::Sender<Arc<Frame>>,
    tx_doubao: broadcast::Sender<Arc<Frame>>,
    control: AtomicBool,
    audio: Arc<AudioState>,
    port: u16,
    urls: Vec<String>,
    interval_ms: AtomicU32,
    doubao_interval_ms: AtomicU32,
    max_width: AtomicU32,
    quality: AtomicU32,
    profile_level: AtomicU32,
    started_unix_ms: u64,
    screen_seq: AtomicU64,
    doubao_seq: AtomicU64,
    capture_us: AtomicU64,
    encode_us: AtomicU64,
    jpeg_bytes: AtomicU64,
    want_screen_until: AtomicU64,
    want_snapshot_until: AtomicU64,
    want_doubao_until: AtomicU64,
    want_raw_until: AtomicU64,
    window_last_ok_ms: AtomicU64,
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn local_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("10.255.255.255:1").ok()?;
    let ip = sock.local_addr().ok()?.ip();
    if ip.is_loopback() || ip.is_unspecified() {
        None
    } else {
        Some(ip.to_string())
    }
}

fn build_urls(port: u16) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(ip) = local_ip() {
        urls.push(format!("http://{ip}:{port}/"));
    }
    urls.push(format!("http://127.0.0.1:{port}/"));
    urls
}

fn scaled_dims(w: usize, h: usize, max_width: u32) -> (usize, usize) {
    if max_width > 0 && w > max_width as usize {
        let nw = max_width as usize;
        let nh = ((h as u64 * nw as u64) / w as u64).max(1) as usize;
        (nw, nh)
    } else {
        (w, h)
    }
}

/// Encode a BGRA (top-down 32-bit DIB) region into JPEG RGB bytes.
/// `rgb` is a reusable scratch buffer; its previous contents are discarded.
fn encode_bgra_scratch(src: &[u8], src_w: usize, src_h: usize, ox: usize, oy: usize, rw: usize, rh: usize, max_width: u32, quality: u8, rgb: &mut Vec<u8>) -> Option<Vec<u8>> {
    if rw < 2 || rh < 2 || src_w == 0 || src_h == 0 || ox + rw > src_w || oy + rh > src_h {
        return None;
    }
    let (w, h) = scaled_dims(rw, rh, max_width);
    if w > u16::MAX as usize || h > u16::MAX as usize {
        return None;
    }
    rgb.clear();
    rgb.reserve(w * h * 3);
    if w == rw && h == rh {
        let stride = src_w * 4;
        for y in 0..h {
            let row = &src[(oy + y) * stride + ox * 4..];
            let mut i = 0;
            for _ in 0..w {
                // Source DIB is BGRA: blue at +0, green at +1, red at +2.
                rgb.push(row[i + 2]);
                rgb.push(row[i + 1]);
                rgb.push(row[i]);
                i += 4;
            }
        }
    } else {
        let sx = rw as f64 / w as f64;
        let sy = rh as f64 / h as f64;
        let mut xs: Vec<(usize, usize, u32)> = Vec::with_capacity(w);
        for dx in 0..w {
            let fx = ((dx as f64 + 0.5) * sx - 0.5).clamp(0.0, (rw - 1) as f64);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(rw - 1);
            xs.push((x0, x1, ((fx - x0 as f64) * 256.0).round() as u32));
        }
        let stride = src_w * 4;
        for dy in 0..h {
            let fy = ((dy as f64 + 0.5) * sy - 0.5).clamp(0.0, (rh - 1) as f64);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(rh - 1);
            let wy = ((fy - y0 as f64) * 256.0).round() as u32;
            let row0 = &src[(oy + y0) * stride + ox * 4..];
            let row1 = &src[(oy + y1) * stride + ox * 4..];
            let wy1 = 256 - wy;
            for &(x0, x1, wx) in &xs {
                let wx1 = 256 - wx;
                let i0 = x0 * 4;
                let i1 = x1 * 4;
                let w00 = wx1 * wy1;
                let w01 = wx * wy1;
                let w10 = wx1 * wy;
                let w11 = wx * wy;
                let r = row0[i0 + 2] as u32 * w00
                    + row0[i1 + 2] as u32 * w01
                    + row1[i0 + 2] as u32 * w10
                    + row1[i1 + 2] as u32 * w11;
                let g = row0[i0 + 1] as u32 * w00
                    + row0[i1 + 1] as u32 * w01
                    + row1[i0 + 1] as u32 * w10
                    + row1[i1 + 1] as u32 * w11;
                let b = row0[i0] as u32 * w00
                    + row0[i1] as u32 * w01
                    + row1[i0] as u32 * w10
                    + row1[i1] as u32 * w11;
                rgb.push((r >> 16) as u8);
                rgb.push((g >> 16) as u8);
                rgb.push((b >> 16) as u8);
            }
        }
    }
    let mut buf = Vec::with_capacity(256 * 1024);
    let mut enc = Encoder::new(&mut buf, quality);
    // 标准/高清用 4:4:4 保留彩色文字边缘；流畅用 4:2:0 降低编码量和带宽。
    enc.set_sampling_factor(if quality >= 68 { SamplingFactor::F_1_1 } else { SamplingFactor::F_2_2 });
    match enc.encode(rgb, w as u16, h as u16, ColorType::Rgb) {
        Ok(()) => Some(buf),
        Err(e) => {
            eprintln!("[capture] jpeg encode failed: {e}");
            None
        }
    }
}

fn encode_bgra(src: &[u8], src_w: usize, src_h: usize, ox: usize, oy: usize, rw: usize, rh: usize, max_width: u32, quality: u8) -> Option<Vec<u8>> {
    let mut scratch = Vec::new();
    encode_bgra_scratch(src, src_w, src_h, ox, oy, rw, rh, max_width, quality, &mut scratch)
}


fn crop_bounds(raw: &RawFrame, x: i32, y: i32, w: i32, h: i32) -> Option<(usize, usize, usize, usize)> {
    crop_bounds_geom(raw.origin_x, raw.origin_y, raw.width, raw.height, x, y, w, h)
}

fn crop_bounds_geom(
    origin_x: i32,
    origin_y: i32,
    raw_w: u32,
    raw_h: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Option<(usize, usize, usize, usize)> {
    if w < 2 || h < 2 {
        return None;
    }
    let left = (x - origin_x).max(0);
    let top = (y - origin_y).max(0);
    let right = (x + w - origin_x).min(raw_w as i32);
    let bottom = (y + h - origin_y).min(raw_h as i32);
    let cw = (right - left).max(0) as usize;
    let ch = (bottom - top).max(0) as usize;
    if cw < 2 || ch < 2 {
        return None;
    }
    Some((left as usize, top as usize, cw, ch))
}

fn region_hash(src: &[u8], src_w: usize, x: usize, y: usize, w: usize, h: usize) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    let stride = src_w * 4;
    let row_bytes = w * 4;
    for row in 0..h {
        let start = (y + row) * stride + x * 4;
        let slice = &src[start..start + row_bytes];
        let mut chunks = slice.chunks_exact(8);
        for chunk in &mut chunks {
            hash ^= u64::from_ne_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        for &b in chunks.remainder() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    hash
}

fn start_capture(state: Arc<AppState>) {
    std::thread::spawn(move || {
        let monitors = match xcap::Monitor::all() {
            Ok(m) => m,
            Err(e) => {
                eprintln!("[capture] Monitor::all failed: {e}");
                return;
            }
        };
        if monitors.is_empty() {
            eprintln!("[capture] no monitors found");
            return;
        }
        let monitor = monitors
            .iter()
            .find(|m| m.is_primary().unwrap_or(false))
            .unwrap_or(&monitors[0]);
        let mx = monitor.x().unwrap_or(0);
        let my = monitor.y().unwrap_or(0);
        let sw = monitor.width().unwrap_or(0);
        let sh = monitor.height().unwrap_or(0);
        eprintln!(
            "[capture] monitor '{}' {}x{} at ({},{})",
            monitor.name().unwrap_or_default(),
            sw,
            sh,
            mx,
            my
        );
        if let Ok(mut g) = state.screen_size.write() {
            *g = format!("{sw}x{sh}");
        }
        let mut cap = match ScreenCapture::new(mx, my, sw as i32, sh as i32) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[capture] capture backend init failed: {e}");
                return;
            }
        };
        let mut cached_doubao: Option<win::WinInfo> = None;
        let mut next_doubao_lookup: u64 = 0;
        let mut last_screen_hash: u64 = 0;
        let mut last_screen_dims: (u32, u32) = (0, 0);
        let mut last_screen_frame: Option<Arc<Frame>> = None;
        let mut last_doubao_hash: u64 = 0;
        let mut last_doubao_dims: (usize, usize) = (0, 0);
        let mut last_doubao_crop: (i32, i32, i32, i32) = (i32::MIN, i32::MIN, 0, 0);
        let mut last_doubao_frame: Option<Arc<Frame>> = None;
        let mut rgb_scratch: Vec<u8> = Vec::new();
        let mut raw_published = false;
        let mut last_profile = state.profile_level.load(Ordering::Relaxed);
        let mut last_stream_send_ms: u64 = 0;
        loop {
            let tick_start = std::time::Instant::now();
            let now = unix_ms();
            let profile_now = state.profile_level.load(Ordering::Relaxed);
            let profile_changed = profile_now != last_profile;
            if profile_changed {
                last_profile = profile_now;
            }
            let max_width = state.max_width.load(Ordering::Relaxed);
            let quality = state.quality.load(Ordering::Relaxed) as u8;
            let interval = Duration::from_millis(state.interval_ms.load(Ordering::Relaxed).max(16) as u64);
            let need_screen = state.tx_screen.receiver_count() > 0
                || now < state.want_screen_until.load(Ordering::Relaxed);
            let need_doubao = false; // 息看：不再常驻单独盯控豆包窗口，窗口仅在切换后抓取

            // Nobody is watching and no snapshot asked for a fresh frame: stay
            // asleep instead of capturing/encoding the desktop twice per tick.
            if !need_screen && !need_doubao {
                let elapsed = tick_start.elapsed();
                if elapsed < interval {
                    std::thread::sleep(interval - elapsed);
                }
                continue;
            }

            // GPU DXGI Desktop Duplication (with GDI fallback). A DXGI timeout
            // means the desktop did not change: skip hashing and encoding and
            // reuse the cached frame. Zero-copy GDI stays as fallback.
            let fresh = match cap.capture(state.interval_ms.load(Ordering::Relaxed).max(16)) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("[capture] capture failed: {e}");
                    let elapsed = tick_start.elapsed();
                    if elapsed < interval {
                        std::thread::sleep(interval - elapsed);
                    }
                    continue;
                }
            };
            state.capture_us.store(cap.last_capture_us(), Ordering::Relaxed);
            let pixels = cap.pixels();
            let desktop_unchanged = !fresh;

            // Only window-handle snapshots/streams need an owned raw copy.
            let want_raw = now < state.want_raw_until.load(Ordering::Relaxed);
            if want_raw {
                if !raw_published || !desktop_unchanged {
                    let raw = Arc::new(RawFrame {
                        origin_x: mx,
                        origin_y: my,
                        width: sw,
                        height: sh,
                        image: pixels.to_vec(),
                    });
                    if let Ok(mut g) = state.raw.write() {
                        *g = Some(raw);
                    }
                    raw_published = true;
                }
            } else if raw_published {
                if let Ok(mut g) = state.raw.write() {
                    *g = None;
                }
                raw_published = false;
            }

            // Full-desktop encode, only when a screen viewer (or snapshot) exists.
            let mut screen_fresh_unchanged = false;
            if need_screen {
                if desktop_unchanged && last_screen_frame.is_some() && !profile_changed {
                    let data = match last_screen_frame.as_ref() {
                        Some(f) => f.data.clone(),
                        None => Arc::new(Vec::new()),
                    };
                    if !data.is_empty() {
                        let publish_now = unix_ms();
                        let frame = Arc::new(Frame { data, tick: publish_now });
                        last_screen_frame = Some(frame.clone());
                        if let Ok(mut g) = state.screen.write() {
                            *g = Some(frame.clone());
                        }
                        state.screen_seq.fetch_add(1, Ordering::Relaxed);
                        // 静态画面不重复推流，避免手机端积压旧帧；快照或 2 秒保活时才补发。
                        let snapshot_wait = publish_now < state.want_snapshot_until.load(Ordering::Relaxed);
                        if snapshot_wait || publish_now.saturating_sub(last_stream_send_ms) >= 2000 {
                            let _ = state.tx_screen.send(frame);
                            last_stream_send_ms = publish_now;
                        }
                        screen_fresh_unchanged = true;
                    }
                } else {
                    let hash = region_hash(pixels, sw as usize, 0, 0, sw as usize, sh as usize);
                let unchanged = !profile_changed
                    && last_screen_frame.is_some()
                    && hash == last_screen_hash
                    && last_screen_dims == (sw as u32, sh as u32);
                if unchanged {
                    let data = match last_screen_frame.as_ref() {
                        Some(f) => f.data.clone(),
                        None => { last_screen_frame = None; Arc::new(Vec::new()) }
                    };
                    if !data.is_empty() {
                        let publish_now = unix_ms();
                        let frame = Arc::new(Frame { data, tick: publish_now });
                        last_screen_frame = Some(frame.clone());
                        if let Ok(mut g) = state.screen.write() {
                            *g = Some(frame.clone());
                        }
                        state.screen_seq.fetch_add(1, Ordering::Relaxed);
                        let snapshot_wait = publish_now < state.want_snapshot_until.load(Ordering::Relaxed);
                        if snapshot_wait || publish_now.saturating_sub(last_stream_send_ms) >= 2000 {
                            let _ = state.tx_screen.send(frame);
                            last_stream_send_ms = publish_now;
                        }
                        screen_fresh_unchanged = true;
                    }
                } else {
                    let enc_start = std::time::Instant::now();
                    if let Some(jpg) = encode_bgra_scratch(
                        pixels,
                        sw as usize,
                        sh as usize,
                        0,
                        0,
                        sw as usize,
                        sh as usize,
                        max_width,
                        quality,
                        &mut rgb_scratch,
                    ) {
                        state.encode_us.store(enc_start.elapsed().as_micros() as u64, Ordering::Relaxed);
                        state.jpeg_bytes.store(jpg.len() as u64, Ordering::Relaxed);
                        if jpg.len() > 1000 {
                            let publish_now = unix_ms();
                            let frame = Arc::new(Frame {
                                data: Arc::new(jpg),
                                tick: publish_now,
                            });
                            last_screen_hash = hash;
                            last_screen_dims = (sw as u32, sh as u32);
                            last_screen_frame = Some(frame.clone());
                            if let Ok(mut g) = state.screen.write() {
                                *g = Some(frame.clone());
                            }
                            state.screen_seq.fetch_add(1, Ordering::Relaxed);
                            let _ = state.tx_screen.send(frame);
                            last_stream_send_ms = publish_now;
                        }
                    }
                }
                }
            }

            // Doubao window encode, only when a doubao viewer (or snapshot) exists.
            if need_doubao {
                if now >= next_doubao_lookup {
                    cached_doubao = win::find_doubao_window();
                    next_doubao_lookup = now + 500;
                }
                if let Some(wi) = cached_doubao.as_ref() {
                    let crop_key = (wi.x, wi.y, wi.w, wi.h);
                    if let Some((cx, cy, cw, ch)) =
                        crop_bounds_geom(mx, my, sw, sh, wi.x, wi.y, wi.w, wi.h)
                    {
                        // If the whole desktop was just compared and unchanged and the
                        // doubao rect did not move, its crop is unchanged too: skip hashing.
                        let screen_covers_doubao = (screen_fresh_unchanged
                            || (desktop_unchanged && last_doubao_frame.is_some()))
                            && last_doubao_crop == crop_key;
                        let hash = if screen_covers_doubao {
                            last_doubao_hash
                        } else {
                            region_hash(pixels, sw as usize, cx, cy, cw, ch)
                        };
                        let unchanged = last_doubao_frame.is_some()
                            && (screen_covers_doubao
                                || (hash == last_doubao_hash && last_doubao_dims == (cw, ch)));
                        let frame_opt = if unchanged {
                            last_doubao_frame.as_ref().map(|f| {
                                Arc::new(Frame { data: f.data.clone(), tick: now })
                            })
                        } else {
                            encode_bgra_scratch(
                                pixels,
                                sw as usize,
                                sh as usize,
                                cx,
                                cy,
                                cw,
                                ch,
                                state.max_width.load(Ordering::Relaxed),
                                state.quality.load(Ordering::Relaxed) as u8,
                                &mut rgb_scratch,
                            )
                            .filter(|jpg| jpg.len() > 1000)
                            .map(|jpg| {
                                last_doubao_hash = hash;
                                last_doubao_dims = (cw, ch);
                                last_doubao_crop = crop_key;
                                Arc::new(Frame { data: Arc::new(jpg), tick: now })
                            })
                        };
                        if let Some(frame) = frame_opt {
                            last_doubao_frame = Some(frame.clone());
                            if let Ok(mut g) = state.doubao.write() {
                                *g = Some(frame.clone());
                            }
                            if let Ok(mut g) = state.doubao_title.write() {
                                *g = wi.title.clone();
                            }
                            if let Ok(mut g) = state.doubao_rect.write() {
                                *g = wi.rect_string();
                            }
                            state.doubao_seq.fetch_add(1, Ordering::Relaxed);
                            let _ = state.tx_doubao.send(frame);
                        }
                    }
                }
            }

            let elapsed = tick_start.elapsed();
            if elapsed < interval {
                std::thread::sleep(interval - elapsed);
            }
        }
    });
}

fn age_of(frame: &Option<Arc<Frame>>, now: u64) -> i64 {
    match frame {
        Some(f) => now.saturating_sub(f.tick) as i64,
        None => 999999,
    }
}

async fn health(State(s): State<Arc<AppState>>) -> Json<Value> {
    let now = unix_ms();
    let (s_age, screen_size) = {
        let g = s.screen.read().ok();
        let age = g.as_ref().map(|x| age_of(x, now)).unwrap_or(999999);
        drop(g);
        let ss = s
            .screen_size
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "0x0".to_string());
        (age, ss)
    };
    let d_age = s
        .doubao
        .read()
        .map(|g| age_of(&g, now))
        .unwrap_or(999999);
    let d_title = s
        .doubao_title
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    let d_rect = s
        .doubao_rect
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    let interval_ms = s.interval_ms.load(Ordering::Relaxed);
    let profile_level = s.profile_level.load(Ordering::Relaxed);
    let profile = QUALITY_PROFILES[profile_index(profile_level)];
    let profiles: Vec<Value> = QUALITY_PROFILES
        .iter()
        .map(|p| {
            json!({
                "level": p.level,
                "key": p.key,
                "label": p.label,
                "hint": p.hint,
                "maxWidth": p.max_width,
                "quality": p.quality,
                "intervalMs": p.interval_ms
            })
        })
        .collect();
    let (a_seq, a_info, a_err) = s.audio.snapshot();
    let win_last = s.window_last_ok_ms.load(Ordering::Relaxed);
    let win_age = if win_last > 0 { now.saturating_sub(win_last) as i64 } else { 999999 };
    Json(json!({
        "ok": true,
        "engine": "rust-xikan",
        "version": VERSION,
        "control": s.control.load(Ordering::Relaxed),
        "screenOff": screen_off::is_off(),
        "screenOffEnabled": screen_off::is_enabled(),
        "port": s.port,
        "screenIntervalMs": interval_ms,
        "doubaoIntervalMs": s.doubao_interval_ms.load(Ordering::Relaxed),
        "maxWidth": s.max_width.load(Ordering::Relaxed),
        "quality": s.quality.load(Ordering::Relaxed),
        "profileLevel": profile.level,
        "profileKey": profile.key,
        "profileLabel": profile.label,
        "profiles": profiles,
        "doubaoTitle": d_title,
        "doubaoRect": d_rect,
        "screenSize": screen_size,
        "doubaoFrameAgeMs": d_age,
        "screenFrameAgeMs": s_age,
        "windowFrameAgeMs": win_age,
        "audioSeq": a_seq,
        "audioInfo": a_info,
        "audioError": a_err,
        "urls": s.urls,
        "seq": s.screen_seq.load(Ordering::Relaxed),
        "doubaoSeq": s.doubao_seq.load(Ordering::Relaxed),
        "frameAgeMs": s_age,
        "captureMs": (s.capture_us.load(Ordering::Relaxed) as f64 / 1000.0 * 10.0).round() / 10.0,
        "encodeMs": (s.encode_us.load(Ordering::Relaxed) as f64 / 1000.0 * 10.0).round() / 10.0,
        "jpegBytes": s.jpeg_bytes.load(Ordering::Relaxed),
        "keepAlive": true,
        "uptimeMs": now.saturating_sub(s.started_unix_ms)
    }))
}

async fn windows() -> Json<Value> {
    let list = match tokio::task::spawn_blocking(|| win::list_windows(false)).await {
        Ok(v) => v,
        Err(_) => Vec::new(),
    };
    let arr: Vec<Value> = list
        .into_iter()
        .take(80)
        .map(|wi| {
            json!({
                "hwnd": wi.hwnd_hex(),
                "pid": wi.pid,
                "proc": wi.proc,
                "title": wi.title,
                "class": wi.class,
                "rect": wi.rect_string(),
                "minimized": wi.minimized
            })
        })
        .collect();
    Json(Value::Array(arr))
}

fn normalize_target(q: &HashMap<String, String>) -> (String, String) {
    let target = "screen".to_string();
    let mut h = q.get("h").cloned().unwrap_or_default();
    if h == "screen" || h == "doubao" {
        h.clear();
    }
    if h.len() < 3
        || !h.starts_with("0x")
        || !h[2..].chars().all(|c| c.is_ascii_hexdigit())
    {
        h.clear();
    }
    (target, h)
}

fn parse_handle_hex(s: &str) -> Option<isize> {
    let hs = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    usize::from_str_radix(hs, 16)
        .ok()
        .filter(|&v| v != 0)
        .map(|v| v as isize)
}

fn valid_window_handle(h: &str) -> Option<isize> {
    let hwnd = parse_handle_hex(h)?;
    if win::find_window_by_handle(hwnd).is_none() || win::is_protected_hwnd(hwnd) {
        return None;
    }
    Some(hwnd)
}

fn capture_window_jpeg(state: &AppState, hwnd: isize) -> Option<Vec<u8>> {
    if win::is_protected_hwnd(hwnd) {
        return None;
    }
    win::find_window_by_handle(hwnd)?;
    let (pixels, w, h) = window_capture::capture_window_bgra(hwnd)?;
    let jpg = encode_bgra(
        &pixels,
        w,
        h,
        0,
        0,
        w,
        h,
        state.max_width.load(Ordering::Relaxed),
        state.quality.load(Ordering::Relaxed) as u8,
    )?;
    state.window_last_ok_ms.store(unix_ms(), Ordering::Relaxed);
    Some(jpg)
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_page(state: &AppState, target: &str, h: &str) -> String {
    let stream_src = if !h.is_empty() {
        format!("/stream?h={}", h)
    } else {
        format!("/stream?target={target}")
    };
    let mut opts = String::from("<option value=''>切换其他可见窗口…</option>");
    for wi in win::list_windows(false) {
        if wi.w * wi.h < 30000 && wi.title.is_empty() {
            continue;
        }
        let hv = wi.hwnd_hex();
        let sel = if hv.eq_ignore_ascii_case(h) {
            " selected"
        } else {
            ""
        };
        let title = if wi.title.is_empty() {
            wi.class.clone()
        } else {
            wi.title.clone()
        };
        let mut label = format!("{} | {} | {}x{}", wi.proc, title, wi.w, wi.h);
        if wi.minimized {
            label = format!("[最小化] {label}");
        }
        if label.chars().count() > 84 {
            label = format!("{}…", label.chars().take(84).collect::<String>());
        }
        opts.push_str(&format!(
            "<option value='{}'{}>{}</option>",
            hv,
            sel,
            html_escape(&label)
        ));
    }
    let tgt = if !h.is_empty() {
        format!("窗口 {h}")
    } else {
        "完整桌面".to_string()
    };
    let urls = state.urls.join("  ");
    let cur_profile = profile_index(state.profile_level.load(Ordering::Relaxed));
    let mut qopts = String::new();
    let qlist: Vec<Value> = QUALITY_PROFILES
        .iter()
        .map(|p| json!({"level": p.level, "key": p.key, "label": p.label, "hint": p.hint}))
        .collect();
    for (i, p) in QUALITY_PROFILES.iter().enumerate() {
        let sel = if i == cur_profile { " selected" } else { "" };
        qopts.push_str(&format!(
            "<option value='{}'{}>{}（{}）</option>",
            p.level,
            sel,
            html_escape(p.label),
            html_escape(p.hint)
        ));
    }
    let page = include_str!("index.html");
    page.replace("__STREAM_SRC__", &html_escape(&stream_src))
        .replace(
            "__ACTIVE_SCREEN__",
            if target == "screen" && h.is_empty() {
                " on"
            } else {
                ""
            },
        )
        .replace("__WINDOW_OPTIONS__", &opts)
        .replace("__QUALITY_OPTIONS__", &qopts)
        .replace("__PROFILE_JSON__", &html_escape(&serde_json::to_string(&qlist).unwrap_or_else(|_| "[]".to_string())))
        .replace("__PROFILE_LEVEL__", &cur_profile.to_string())
        .replace("__TGT__", &html_escape(&tgt))
        .replace("__PORT__", &state.port.to_string())
        .replace("__URLS__", &html_escape(&urls))
        .replace("__VERSION__", VERSION)
}

async fn index(State(s): State<Arc<AppState>>, Query(q): Query<HashMap<String, String>>) -> Html<String> {
    let (target, mut h) = normalize_target(&q);
    if !h.is_empty() && valid_window_handle(&h).is_none() {
        h.clear();
    }
    Html(render_page(&s, &target, &h))
}

fn multipart_chunk(jpg: &[u8]) -> Vec<u8> {
    let head = format!(
        "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
        jpg.len()
    );
    let mut out = Vec::with_capacity(head.len() + jpg.len() + 2);
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(jpg);
    out.extend_from_slice(b"\r\n");
    out
}

fn mjpeg_response(
    rx: broadcast::Receiver<Arc<Frame>>,
    initial: Option<Arc<Frame>>,
) -> Response {
    let init = stream::iter(initial.into_iter());
    let live = BroadcastStream::new(rx).filter_map(|msg| async move { msg.ok() });
    let body_stream = init.chain(live).map(|frame| {
        Ok::<Bytes, io::Error>(Bytes::from(multipart_chunk(&frame.data)))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            "multipart/x-mixed-replace; boundary=frame",
        )
        .header(
            header::CACHE_CONTROL,
            "no-cache, no-store, must-revalidate",
        )
        .body(Body::from_stream(body_stream))
        .unwrap()
}

async fn stream(State(s): State<Arc<AppState>>, Query(q): Query<HashMap<String, String>>) -> Response {
    let (target, h) = normalize_target(&q);
    if !h.is_empty() {
        let Some(hwnd) = valid_window_handle(&h) else {
            return (StatusCode::FORBIDDEN, "protected or invalid window").into_response();
        };
        let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(4);
        let state = s.clone();
        tokio::spawn(async move {
            loop {
                if let Some(jpg) = capture_window_jpeg(&state, hwnd) {
                    if jpg.len() > 500 {
                        let bytes = Bytes::from(multipart_chunk(&jpg));
                        if tx.send(Ok(bytes)).await.is_err() {
                            break;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(320)).await;
            }
        });
        let body_stream = ReceiverStream::new(rx);
        return Response::builder()
            .status(StatusCode::OK)
            .header(
                header::CONTENT_TYPE,
                "multipart/x-mixed-replace; boundary=frame",
            )
            .header(
                header::CACHE_CONTROL,
                "no-cache, no-store, must-revalidate",
            )
            .body(Body::from_stream(body_stream))
            .unwrap();
    }
    let _ = target;
    let rx = s.tx_screen.subscribe();
    let initial = s.screen.read().ok().and_then(|g| g.clone());
    mjpeg_response(rx, initial)
}

async fn snapshot(State(s): State<Arc<AppState>>, Query(q): Query<HashMap<String, String>>) -> Response {
    let (_target, h) = normalize_target(&q);
    let data: Option<Vec<u8>> = if !h.is_empty() {
        match valid_window_handle(&h) {
            Some(hwnd) => capture_window_jpeg(&s, hwnd),
            None => None,
        }
    } else {
        let deadline = unix_ms() + 900;
        let prev_seq = s.screen_seq.load(Ordering::Relaxed);
        s.want_screen_until.store(deadline, Ordering::Relaxed);
        s.want_snapshot_until.store(deadline, Ordering::Relaxed);
        let wait_start = std::time::Instant::now();
        while s.screen_seq.load(Ordering::Relaxed) == prev_seq {
            if wait_start.elapsed() >= Duration::from_millis(750) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        s.screen
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|f| f.data.as_ref().clone()))
    };
    match data {
        Some(b) if b.len() > 0 => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/jpeg")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(b))
            .unwrap(),
        _ => (StatusCode::SERVICE_UNAVAILABLE, "No Frame").into_response(),
    }
}

async fn quality_get(
    State(s): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let before = s.profile_level.load(Ordering::Relaxed);
    if let Some(raw) = q.get("level") {
        let trimmed = raw.trim();
        let by_key = QUALITY_PROFILES
            .iter()
            .find(|p| p.key.eq_ignore_ascii_case(trimmed))
            .map(|p| p.level);
        let parsed = by_key.or_else(|| trimmed.parse::<u32>().ok().map(|v| profile_index(v) as u32));
        if let Some(level) = parsed {
            apply_profile(&s, level);
        }
    }
    let cur = s.profile_level.load(Ordering::Relaxed);
    let p = QUALITY_PROFILES[profile_index(cur)];
    Json(json!({
        "ok": true,
        "changed": cur != before,
        "level": p.level,
        "key": p.key,
        "label": p.label,
        "maxWidth": s.max_width.load(Ordering::Relaxed),
        "quality": s.quality.load(Ordering::Relaxed),
        "intervalMs": s.interval_ms.load(Ordering::Relaxed)
    }))
}

async fn control_get(
    State(s): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    if let Some(on) = q.get("on") {
        if !on.is_empty() {
            let nv = on == "1"
                || on.eq_ignore_ascii_case("true")
                || on.eq_ignore_ascii_case("on");
            s.control.store(nv, Ordering::Relaxed);
            // 网页端开关同时落盘，重启后保留；设置窗口保存时写同一份配置
            if config::set_remote_input(nv) {
                eprintln!("[control] {} (persisted)", if nv { "ON" } else { "OFF" });
            } else {
                eprintln!("[control] {} (persist failed)", if nv { "ON" } else { "OFF" });
            }
        }
    }
    Json(json!({"ok": true, "control": s.control.load(Ordering::Relaxed)}))
}

async fn input(
    State(s): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if !s.control.load(Ordering::Relaxed) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok": false, "error": "control disabled"})),
        )
            .into_response();
    }
    let qc = q.clone();
    let res = tokio::task::spawn_blocking(move || win::do_input(&qc))
        .await
        .unwrap_or_else(|e| Err(format!("input task failed: {e}")));
    match res {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => {
            eprintln!("[input] blocked/err: {e}");
            (
                StatusCode::FORBIDDEN,
                Json(json!({"ok": false, "error": e})),
            )
                .into_response()
        }
    }
}

async fn audio_chunk(
    State(s): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let seq = q
        .get("seq")
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(-1);
    match s.audio.get_chunk(seq) {
        Some((sseq, wav)) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "audio/wav")
            .header("X-Audio-Seq", sseq.to_string())
            .header(header::CACHE_CONTROL, "no-cache, no-store, must-revalidate")
            .body(Body::from(wav))
            .unwrap(),
        None => Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header(header::CONTENT_TYPE, "audio/wav")
            .header(header::CACHE_CONTROL, "no-cache, no-store, must-revalidate")
            .body(Body::empty())
            .unwrap(),
    }
}

fn is_private_or_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.is_link_local(),
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                v4.is_loopback() || v4.is_private() || v4.is_link_local()
            } else {
                v.is_loopback()
            }
        }
    }
}

async fn lan_only(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    if is_private_or_loopback(addr.ip()) {
        next.run(req).await
    } else {
        (StatusCode::FORBIDDEN, "LAN only").into_response()
    }
}

#[tokio::main]
async fn main() {
    // 安装程序引导已完成基础配置；程序启动只读配置，不再弹首次向导
    config::ensure_file();
    let app_cfg = config::get();
    let mut port: u16 = app_cfg.port;
    let mut profile_arg: Option<u32> = None;
    let mut interval_arg: Option<u32> = None;
    let mut width_arg: Option<u32> = None;
    let mut quality_arg: Option<u8> = None;
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                if i + 1 < args.len() {
                    port = args[i + 1].parse().unwrap_or(port);
                }
                i += 2;
            }
            "--profile" => {
                if i + 1 < args.len() {
                    let raw = args[i + 1].trim();
                    let by_key = QUALITY_PROFILES
                        .iter()
                        .find(|p| p.key.eq_ignore_ascii_case(raw))
                        .map(|p| p.level);
                    profile_arg = by_key.or_else(|| raw.parse::<u32>().ok().map(|v| profile_index(v) as u32));
                }
                i += 2;
            }
            "--interval-ms" => {
                if i + 1 < args.len() {
                    interval_arg = args[i + 1].parse().ok();
                }
                i += 2;
            }
            "--max-width" => {
                if i + 1 < args.len() {
                    width_arg = args[i + 1].parse().ok();
                }
                i += 2;
            }
            "--quality" => {
                if i + 1 < args.len() {
                    quality_arg = args[i + 1].parse().ok();
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    // 未指定 --profile 时用设置里的画质档位；旧参数仅在显式传入时覆盖。
    let initial_profile = match profile_arg {
        Some(level) => profile_index(level),
        None => profile_index(app_cfg.quality as u32),
    };
    let p0 = QUALITY_PROFILES[initial_profile];
    let profile_level = p0.level;
    let interval_ms = interval_arg.unwrap_or(p0.interval_ms).max(16);
    let max_width = width_arg.unwrap_or(p0.max_width);
    let quality = quality_arg.unwrap_or(p0.quality);
    if let Some(code) = screen_off::handle_cli(&args) {
        std::process::exit(code);
    }
    // --vdd-apply：管理员进程专用，写对齐 EDID 并重载虚拟显示设备后立即退出
    if args.iter().any(|a| a == "--vdd-apply") {
        match vdd_edid::apply_and_reload() {
            Ok(msg) => {
                eprintln!("[xikan] vdd apply ok: {msg}");
                screen_off::logf(&format!("VDD_EDID APPLY_DONE {msg}"));
            }
            Err(err) => {
                eprintln!("[xikan] vdd apply failed: {err}");
                screen_off::logf(&format!("VDD_EDID APPLY_ERR {err}"));
            }
        }
        std::process::exit(0);
    }
    // --vdd-align：普通权限入口（安装器装完调用）。已对齐直接返回；未对齐写盘并自我提权重载
    if args.iter().any(|a| a == "--vdd-align") {
        match vdd_edid::ensure_aligned(true) {
            Ok(msg) => {
                eprintln!("[xikan] vdd align ok: {msg}");
                screen_off::logf(&format!("VDD_EDID ALIGN_DONE {msg}"));
            }
            Err(err) => {
                eprintln!("[xikan] vdd align failed: {err}");
                screen_off::logf(&format!("VDD_EDID ALIGN_ERR {err}"));
            }
        }
        std::process::exit(0);
    }
    let daemon_mode = args.iter().any(|a| a == "--daemon");
    let enable_screen_off = !args.iter().any(|a| a == "--no-screen-off");
    let want_settings = app_cfg.open_settings_on_launch
        || args.iter().any(|a| a == "--settings");
    if enable_screen_off && !daemon_mode && screen_off::is_running() {
        // 已在运行：再次双击图标一律视为"打开设置窗口"，不再受"启动时打开设置"开关影响
        // （那个开关只决定首次启动要不要自动弹设置，不该让用户点了图标却没反应）
        let ok = screen_off::request_open_settings();
        screen_off::logf(&format!("SECOND_LAUNCH open_settings={}", if ok { "True" } else { "False" }));
        eprintln!("[xikan] already running; settings window requested");
        return;
    }
    let (tx_screen, _) = broadcast::channel::<Arc<Frame>>(8);
    let (tx_doubao, _) = broadcast::channel::<Arc<Frame>>(8);
    let audio = Arc::new(AudioState::new());
    let state = Arc::new(AppState {
        screen: RwLock::new(None),
        doubao: RwLock::new(None),
        raw: RwLock::new(None),
        doubao_title: RwLock::new(String::new()),
        doubao_rect: RwLock::new(String::new()),
        screen_size: RwLock::new("0x0".to_string()),
        tx_screen,
        tx_doubao,
        control: AtomicBool::new(app_cfg.allow_remote_input),
        audio: audio.clone(),
        port,
        urls: build_urls(port),
        interval_ms: AtomicU32::new(interval_ms),
        doubao_interval_ms: AtomicU32::new(interval_ms),
        max_width: AtomicU32::new(max_width),
        quality: AtomicU32::new(quality as u32),
        profile_level: AtomicU32::new(profile_level),
        started_unix_ms: unix_ms(),
        screen_seq: AtomicU64::new(0),
        doubao_seq: AtomicU64::new(0),
        capture_us: AtomicU64::new(0),
        encode_us: AtomicU64::new(0),
        jpeg_bytes: AtomicU64::new(0),
        want_screen_until: AtomicU64::new(0),
        want_snapshot_until: AtomicU64::new(0),
        want_doubao_until: AtomicU64::new(0),
        want_raw_until: AtomicU64::new(0),
        window_last_ok_ms: AtomicU64::new(0),
    });
    start_capture(state.clone());
    audio::start_audio_capture(audio);
    // 虚拟屏 EDID 自适应：后台延迟执行，避免和启动抢显示设备
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(5));
        let _ = vdd_edid::ensure_aligned(true);
    });
    let app = Router::new()
        .route("/", get(index))
        .route("/index.html", get(index))
        .route("/health", get(health))
        .route("/snapshot", get(snapshot))
        .route("/stream", get(stream))
        .route("/windows", get(windows))
        .route("/quality", get(quality_get).post(quality_get))
        .route("/control", get(control_get).post(control_get))
        .route("/input", get(input).post(input))
        .route("/audio", get(audio_chunk))
        .layer(middleware::from_fn(lan_only))
        .with_state(state);
    let addr = format!("0.0.0.0:{port}");
    let listener = match TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("bind {addr} failed: {e}");
            std::process::exit(1);
        }
    };
    eprintln!("[server] rust viewer {VERSION} listening on http://{addr}/");
    if enable_screen_off {
        screen_off::start(port);
        if args.iter().any(|a| a == "--open") {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(900));
                screen_off::open_browser();
            });
        } else {
            let label = config::get().hotkey.label();
            eprintln!("[xikan] tray ready: right-click the XK icon for menu, {label} to screen off");
        }
        if want_settings {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                settings::open();
            });
        }
    }
    if let Err(e) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    {
        eprintln!("server error: {e}");
    }
}

