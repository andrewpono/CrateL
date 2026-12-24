//! Native entry icons: background extraction and an on-disk cache.
//!
//! Extracting an icon from the Windows shell costs ~20 ms per entry (mostly
//! `SHGetFileInfoW`, which resolves the shortcut and reads the program's
//! resources), so a tab with a few dozen entries took ~1 s to fill. So we
//! save finished icons as PNG in a cache (`config::icon_cache_dir`) and show
//! them right away at startup; then we re-extract them in the background and
//! replace those that changed (e.g. after a program update).
//!
//! A few fixed threads share one queue: first the icons the window asks for
//! (in drawing order, i.e. top down), only then checking icons taken from
//! the cache.
//!
//! An icon arrives at the size it is drawn at (`px`, screen pixels) — the
//! GPU draws it 1:1. Scaling a 256x256 image on the GPU gave jagged edges:
//! the egui-wgpu renderer has no mipmaps, so at 256 → 32 it samples 4 of 64
//! source pixels. The source is the "large" icon from the jumbo list
//! (`native_icon_rgba`, cached as `<hash>.png`); for a smaller `px`:
//! * `IconMode::Sharp` — the shell gives the icon at exactly that size
//!   (a hand-drawn variant, e.g. 32x32), cached as `<hash>_<px>.png`;
//! * `IconMode::Smooth` — we shrink the large one ourselves, averaging (like Qt in DeskL).
//!
//! An icon whose largest variant is smaller than `px` (e.g. 48x48 on a 96
//! tile) arrives at its own size — the window draws it centered, without
//! enlarging, like Explorer.
//!
//! `chunks_exact`: clippy's suggested `as_chunks` is unstable
//! (see `platform/windows.rs`).
#![allow(clippy::chunks_exact_to_as_chunks)]

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};

use crate::config::{self, IconMode};
use crate::platform;

/// More threads barely help: the shell does much of its work serially anyway
/// (measured: 44 shortcuts — 1 thread ~1.0 s, 4 threads ~0.6 s, 16 threads ~0.6 s).
const WORKERS: usize = 4;

/// We never save larger icons (the "jumbo" list gives at most 256x256), so a
/// larger file in the cache is corrupt or not ours.
const MAX_CACHED_SIZE: u32 = 1024;

/// Which icon the window asks for. `generation` grows when the mode changes —
/// the window ignores results of requests made before the change.
#[derive(Clone)]
pub struct IconRequest {
    pub path: PathBuf,
    pub px: u32,
    pub mode: IconMode,
    pub generation: u32,
}

/// Request result: a texture, or `None` — the file has no icon.
pub struct IconResult {
    pub request: IconRequest,
    pub texture: Option<egui::TextureHandle>,
}

#[derive(Clone)]
struct Rgba {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

enum Job {
    /// The window needs an icon: from the cache, or from the shell if it isn't there.
    Load(IconRequest),
    /// The icon came from the cache; extract it again and replace it if it
    /// changed (or save it to the cache if it isn't there).
    Refresh(IconRequest),
}

#[derive(Default)]
struct Queue {
    load: VecDeque<IconRequest>,
    refresh: VecDeque<IconRequest>,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    cache: AtomicBool,
    ctx: egui::Context,
    tx: Sender<IconResult>,
}

pub struct IconLoader {
    shared: Arc<Shared>,
    rx: Receiver<IconResult>,
}

impl IconLoader {
    pub fn new(ctx: &egui::Context, cache: bool) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::default()),
            wake: Condvar::new(),
            cache: AtomicBool::new(cache),
            ctx: ctx.clone(),
            tx,
        });
        for _ in 0..WORKERS {
            let shared = shared.clone();
            std::thread::spawn(move || {
                platform::current::init_com();
                loop {
                    let job = shared.next_job();
                    shared.run(job);
                }
            });
        }
        IconLoader { shared, rx }
    }

    /// Requests an icon; the result arrives via `try_recv`.
    pub fn request(&self, request: IconRequest) {
        self.shared.push(|q| q.load.push_back(request));
    }

    pub fn try_recv(&self) -> Option<IconResult> {
        self.rx.try_recv().ok()
    }

    /// Turns the cache on/off. Turning it off deletes its folder; turning it on
    /// saves the icons already shown in the window (`shown`) to it.
    pub fn set_cache(&self, enabled: bool, shown: Vec<IconRequest>) {
        self.shared.cache.store(enabled, Ordering::Release);
        if enabled {
            self.shared.push(|q| q.refresh.extend(shown));
        } else {
            self.shared.push(|q| q.refresh.clear());
            std::thread::spawn(|| {
                if let Some(dir) = config::icon_cache_dir() {
                    let _ = fs::remove_dir_all(dir);
                }
            });
        }
    }

    /// In the background, removes from the cache icons of entries that are gone
    /// (deleted, moved, renamed), leftovers of interrupted writes, and icons
    /// in sizes the tab no longer uses. `tabs`: tab id and its icon sizes
    /// (px); an empty size list — large icons only.
    pub fn prune(&self, tabs: Vec<(String, Vec<u32>)>) {
        if !self.shared.cache.load(Ordering::Acquire) {
            return;
        }
        std::thread::spawn(move || {
            let mut keep = HashSet::new();
            for (id, sizes) in &tabs {
                let Some(dir) = config::tab_dir(id) else {
                    continue;
                };
                for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                    let path = entry.path();
                    keep.insert(cache_file_name(&path, None));
                    keep.extend(sizes.iter().map(|&px| cache_file_name(&path, Some(px))));
                }
            }
            let Some(dir) = config::icon_cache_dir() else {
                return;
            };
            for file in fs::read_dir(dir).into_iter().flatten().flatten() {
                if !keep.contains(file.file_name().to_string_lossy().as_ref()) {
                    let _ = fs::remove_file(file.path());
                }
            }
        });
    }
}

impl Shared {
    fn push(&self, edit: impl FnOnce(&mut Queue)) {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        edit(&mut queue);
        drop(queue);
        self.wake.notify_all();
    }

    /// Waits for a job (threads live until the process ends).
    fn next_job(&self) -> Job {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(path) = queue.load.pop_front() {
                return Job::Load(path);
            }
            if let Some(path) = queue.refresh.pop_front() {
                return Job::Refresh(path);
            }
            queue = self.wake.wait(queue).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn caching(&self) -> bool {
        self.cache.load(Ordering::Acquire)
    }

    fn run(&self, job: Job) {
        match job {
            Job::Load(request) => self.load(request),
            Job::Refresh(request) => self.refresh(request),
        }
    }

    fn load(&self, request: IconRequest) {
        let caching = self.caching();
        let path = &request.path;
        if caching && request.mode == IconMode::Sharp {
            if let Some(icon) = read_cached(path, Some(request.px)) {
                self.send(&request, Some(icon));
                self.push(|q| q.refresh.push_back(request));
                return;
            }
        }
        let cached = if caching {
            read_cached(path, None)
        } else {
            None
        };
        let from_cache = cached.is_some();
        let large = cached.or_else(|| {
            let icon = extract(path);
            if let (true, Some(icon)) = (caching, &icon) {
                let _ = write_cached(path, None, icon);
            }
            icon
        });
        let Some(large) = large else {
            self.send(&request, None);
            return;
        };
        let (icon, from_shell) = sized(path, large, request.px, request.mode);
        if caching && from_shell {
            let _ = write_cached(path, Some(request.px), &icon);
        }
        self.send(&request, Some(icon));
        if from_cache {
            self.push(|q| q.refresh.push_back(request));
        }
    }

    fn refresh(&self, request: IconRequest) {
        if !self.caching() {
            return;
        }
        let path = &request.path;
        // No icon now (e.g. a disconnected drive) — keep the cached one.
        let Some(large) = extract(path) else {
            return;
        };
        let large_changed = !read_cached(path, None).is_some_and(|c| same_icon(&c, &large));
        if large_changed {
            let _ = write_cached(path, None, &large);
        }
        let (icon, from_shell) = sized(path, large, request.px, request.mode);
        let changed = if from_shell {
            let changed =
                !read_cached(path, Some(request.px)).is_some_and(|c| same_icon(&c, &icon));
            if changed {
                let _ = write_cached(path, Some(request.px), &icon);
            }
            changed
        } else {
            // The icon at this size is now the large one itself (e.g. the program
            // got a smaller icon) — an old one from the shell must not hide it.
            let stale =
                cache_path(path, Some(request.px)).is_some_and(|f| fs::remove_file(f).is_ok());
            large_changed || stale
        };
        if changed {
            self.send(&request, Some(icon));
        }
    }

    fn send(&self, request: &IconRequest, icon: Option<Rgba>) {
        let texture = icon.map(|icon| {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.pixels,
            );
            self.ctx.load_texture(
                format!("{}@{}", request.path.to_string_lossy(), request.px),
                image,
                egui::TextureOptions::LINEAR,
            )
        });
        let _ = self.tx.send(IconResult {
            request: request.clone(),
            texture,
        });
        self.ctx.request_repaint();
    }
}

/// The icon at size `px` from the large one (`large`). Second element: whether
/// the shell made the image (then it's worth caching — extraction takes a while).
/// A large icon smaller than `px` is not enlarged — it comes as it is.
fn sized(path: &Path, large: Rgba, px: u32, mode: IconMode) -> (Rgba, bool) {
    if large.width.max(large.height) <= px {
        return (large, false);
    }
    if mode == IconMode::Sharp {
        let exact =
            platform::current::native_icon_at_size(&icon_source(path).to_string_lossy(), px);
        if let Some((width, height, pixels)) = exact {
            let icon = Rgba {
                width,
                height,
                pixels,
            };
            return (icon, true);
        }
    }
    (shrink(&large, px), false)
}

/// Shrinks the image so the longer side is `size` pixels, averaging all
/// source pixels under each output pixel (with fractional weights at the
/// edges) — like Qt's smooth scaling in DeskL. Colors are alpha-weighted so
/// the transparent background's color doesn't tint the edges.
fn shrink(src: &Rgba, size: u32) -> Rgba {
    let long = src.width.max(src.height);
    if size == 0 || size >= long {
        return src.clone();
    }
    let scaled = |len: u32| ((len as f32 * size as f32 / long as f32).round() as u32).max(1);
    let (width, height) = (scaled(src.width), scaled(src.height));
    let premultiplied: Vec<[f32; 4]> = src
        .pixels
        .chunks_exact(4)
        .map(|p| {
            let a = f32::from(p[3]) / 255.0;
            [
                f32::from(p[0]) * a,
                f32::from(p[1]) * a,
                f32::from(p[2]) * a,
                f32::from(p[3]),
            ]
        })
        .collect();
    let (src_w, src_h) = (src.width as usize, src.height as usize);
    let (dst_w, dst_h) = (width as usize, height as usize);
    // Horizontal first (dst_w x src_h), then vertical (dst_w x dst_h).
    let columns = area_weights(src.width, width);
    let mut rows_pass = vec![[0f32; 4]; dst_w * src_h];
    for y in 0..src_h {
        for (x, weights) in columns.iter().enumerate() {
            let out = &mut rows_pass[y * dst_w + x];
            for &(sx, w) in weights {
                let p = premultiplied[y * src_w + sx];
                for c in 0..4 {
                    out[c] += p[c] * w;
                }
            }
        }
    }
    let rows = area_weights(src.height, height);
    let mut pixels = Vec::with_capacity(dst_w * dst_h * 4);
    for weights in &rows {
        for x in 0..dst_w {
            let mut acc = [0f32; 4];
            for &(sy, w) in weights {
                let p = rows_pass[sy * dst_w + x];
                for c in 0..4 {
                    acc[c] += p[c] * w;
                }
            }
            let a = acc[3];
            if a < 0.5 {
                pixels.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let unpremultiply = 255.0 / a;
            for &value in &acc[..3] {
                pixels.push((value * unpremultiply).round().clamp(0.0, 255.0) as u8);
            }
            pixels.push(a.round().clamp(0.0, 255.0) as u8);
        }
    }
    Rgba {
        width,
        height,
        pixels,
    }
}

/// For each output pixel: the source pixels it covers, each weighted by the
/// covered fraction (weights sum to 1).
fn area_weights(src_len: u32, dst_len: u32) -> Vec<Vec<(usize, f32)>> {
    let scale = src_len as f32 / dst_len as f32;
    (0..dst_len)
        .map(|i| {
            let (start, end) = (i as f32 * scale, (i + 1) as f32 * scale);
            let first = start.floor() as u32;
            let last = (end.ceil() as u32).min(src_len);
            (first..last)
                .filter_map(|s| {
                    let covered = end.min(s as f32 + 1.0) - start.max(s as f32);
                    (covered > 0.0).then_some((s as usize, covered / scale))
                })
                .collect()
        })
        .collect()
}

/// The file whose icon stands for the entry. For a .url shortcut that is its
/// own icon file or the default browser, as Explorer shows it: asking the
/// shell for the .url's icon loads Windows' Internet Shortcut handler into
/// CrateL, and that handler touches the Favorites folder, which Controlled
/// Folder Access blocks for an unsigned program. Only when no browser is
/// found does the shell get the .url itself.
fn icon_source(path: &Path) -> PathBuf {
    if !crate::entries::is_url_file(path) {
        return path.to_path_buf();
    }
    crate::entries::url_icon_file(path)
        .or_else(platform::current::default_browser)
        .unwrap_or_else(|| path.to_path_buf())
}

fn extract(path: &Path) -> Option<Rgba> {
    platform::current::native_icon_rgba(&icon_source(path).to_string_lossy()).map(
        |(width, height, pixels)| Rgba {
            width,
            height,
            pixels,
        },
    )
}

/// The shell doesn't scale icons quite reproducibly: the same icon extracted
/// twice can differ by 1 in a few hundred pixels. Such differences are
/// invisible, so they're not worth replacing the icon and rewriting the cache.
/// A real change is a different size (e.g. 48x48 instead of 256x256 — a cold
/// shell may give a weaker variant first) or clearly different pixels.
fn same_icon(a: &Rgba, b: &Rgba) -> bool {
    const TOLERANCE: u8 = 2;
    a.width == b.width
        && a.height == b.height
        && a.pixels.len() == b.pixels.len()
        && a.pixels
            .iter()
            .zip(&b.pixels)
            .all(|(x, y)| x.abs_diff(*y) <= TOLERANCE)
}

/// Cache file name: a hash of the entry path (FNV-1a 64), stable across Rust
/// versions — unlike `DefaultHasher`. The large icon is `<hash>.png`, a
/// shell icon at size `px` is `<hash>_<px>.png`.
fn cache_file_name(path: &Path, px: Option<u32>) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.to_string_lossy().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    match px {
        Some(px) => format!("{hash:016x}_{px}.png"),
        None => format!("{hash:016x}.png"),
    }
}

fn cache_path(path: &Path, px: Option<u32>) -> Option<PathBuf> {
    config::icon_cache_dir().map(|dir| dir.join(cache_file_name(path, px)))
}

fn read_cached(path: &Path, px: Option<u32>) -> Option<Rgba> {
    let bytes = fs::read(cache_path(path, px)?).ok()?;
    decode_png(&bytes)
}

/// Writes via a temp file so another thread never reads half a PNG.
fn write_cached(path: &Path, px: Option<u32>, icon: &Rgba) -> std::io::Result<()> {
    let png = encode_png(icon);
    let target = cache_path(path, px).ok_or_else(|| std::io::Error::other("no cache folder"))?;
    if let Some(dir) = target.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = target.with_extension(format!("tmp{:?}", std::thread::current().id()));
    fs::write(&tmp, &png)?;
    fs::rename(&tmp, &target).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

fn encode_png(icon: &Rgba) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, icon.width, icon.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let written = encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&icon.pixels));
    if written.is_err() {
        out.clear();
    }
    out
}

fn decode_png(bytes: &[u8]) -> Option<Rgba> {
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().ok()?;
    let info = reader.info();
    if info.color_type != png::ColorType::Rgba
        || info.bit_depth != png::BitDepth::Eight
        || info.width > MAX_CACHED_SIZE
        || info.height > MAX_CACHED_SIZE
    {
        return None;
    }
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut pixels).ok()?;
    pixels.truncate(frame.buffer_size());
    Some(Rgba {
        width: frame.width,
        height: frame.height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip_keeps_pixels() {
        let pixels: Vec<u8> = (0..3 * 2 * 4).map(|i| (i * 11) as u8).collect();
        let icon = Rgba {
            width: 3,
            height: 2,
            pixels: pixels.clone(),
        };
        let png = encode_png(&icon);
        let back = decode_png(&png).expect("decodes");
        assert_eq!((back.width, back.height), (3, 2));
        assert_eq!(back.pixels, pixels);
    }

    #[test]
    fn same_icon_ignores_rounding_noise_only() {
        let icon = |pixels: Vec<u8>, width| Rgba {
            width,
            height: 1,
            pixels,
        };
        let base = icon(vec![10, 20, 30, 255, 0, 0, 0, 0], 2);
        assert!(same_icon(
            &base,
            &icon(vec![11, 19, 30, 254, 0, 1, 0, 0], 2)
        ));
        assert!(!same_icon(
            &base,
            &icon(vec![40, 20, 30, 255, 0, 0, 0, 0], 2)
        ));
        assert!(!same_icon(&base, &icon(vec![10, 20, 30, 255], 1)));
    }

    #[test]
    fn cache_file_name_is_stable_and_distinct() {
        let a = cache_file_name(Path::new(r"C:\tabs\1\app.lnk"), None);
        assert_eq!(a, cache_file_name(Path::new(r"C:\tabs\1\app.lnk"), None));
        assert_ne!(a, cache_file_name(Path::new(r"C:\tabs\2\app.lnk"), None));
        assert!(a.ends_with(".png") && a.len() == 20);
        let sized = cache_file_name(Path::new(r"C:\tabs\1\app.lnk"), Some(32));
        assert_eq!(sized, format!("{}_32.png", &a[..16]));
    }

    #[test]
    fn shrink_averages_area_and_keeps_transparent_edges_clean() {
        // 4x4: left half red, right half transparent (with a green
        // "background color" that must not tint the result).
        let mut pixels = Vec::new();
        for _ in 0..4 {
            pixels.extend_from_slice(&[255, 0, 0, 255, 255, 0, 0, 255]);
            pixels.extend_from_slice(&[0, 255, 0, 0, 0, 255, 0, 0]);
        }
        let src = Rgba {
            width: 4,
            height: 4,
            pixels,
        };
        let half = shrink(&src, 2);
        assert_eq!((half.width, half.height), (2, 2));
        assert_eq!(&half.pixels[..8], &[255, 0, 0, 255, 0, 0, 0, 0]);
        let one = shrink(&src, 1);
        assert_eq!(one.pixels, vec![255, 0, 0, 128]);
        // Odd scale: 4 → 3, alpha sum preserved (fractional weights).
        let three = shrink(&src, 3);
        let alpha: u32 = three.pixels.chunks_exact(4).map(|p| u32::from(p[3])).sum();
        assert!(alpha.abs_diff(3 * 3 * 255 / 2) <= 3, "alpha sum {alpha}");
        assert!(three.pixels.chunks_exact(4).all(|p| p[1] == 0));
        // Smaller than the requested size — unchanged (we don't enlarge).
        assert_eq!(shrink(&src, 8).width, 4);
    }
}
