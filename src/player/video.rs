//! LibVLC owns audio and decoding. The UI only ever receives the latest decoded
//! frame. No seek, media change or decoder callback holds an egui context lock.
use anyhow::{bail, Context, Result};
use eframe::egui::{Color32, ColorImage};
use libloading::Library;
use std::{
    ffi::{c_char, c_void, CString},
    path::{Path, PathBuf},
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc, Mutex, MutexGuard, OnceLock,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

type Ptr = *mut c_void;
type Setup =
    unsafe extern "C" fn(*mut Ptr, *mut c_char, *mut u32, *mut u32, *mut u32, *mut u32) -> u32;
type Lock = unsafe extern "C" fn(Ptr, *mut Ptr) -> Ptr;
type Unlock = unsafe extern "C" fn(Ptr, Ptr, *const Ptr);
type Display = unsafe extern "C" fn(Ptr, Ptr);
type Clean = unsafe extern "C" fn(Ptr);

macro_rules! table {
    ($($key:ident : fn($($arg:ty),*) $(-> $ret:ty)? ;)+) => {
        struct Vlc {
            $($key: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)+
            _library: Library,
        }
        impl Vlc {
            fn load(folder:&Path)->Result<Self> {
                let dll = folder.join("libvlc.dll");
                if !dll.is_absolute() || !dll.is_file() { bail!("缺少内置播放器组件 vlc/libvlc.dll") }
                // Restrict dependency lookup to this absolute DLL's directory and
                // the default safe search locations, never the process working directory.
                unsafe {
                    #[cfg(windows)]
                    let lib:Library=libloading::os::windows::Library::load_with_flags(
                        dll,0x100 | 0x1000
                    ).context("无法载入内置播放器")?.into();
                    #[cfg(not(windows))]
                    let lib=Library::new(dll)?;
                    Ok(Self {
                        $($key:*lib.get(concat!("libvlc_",stringify!($key),"\0").as_bytes())?,)+
                        _library:lib,
                    })
                }
            }
        }
    }
}

table! {
    new: fn(i32,*const *const c_char) -> Ptr;
    release: fn(Ptr);
    media_new_path: fn(Ptr,*const c_char) -> Ptr;
    media_add_option: fn(Ptr,*const c_char);
    media_release: fn(Ptr);
    media_player_new: fn(Ptr) -> Ptr;
    media_player_release: fn(Ptr);
    media_player_set_media: fn(Ptr,Ptr);
    media_player_play: fn(Ptr) -> i32;
    media_player_stop: fn(Ptr);
    media_player_get_time: fn(Ptr) -> i64;
    media_player_get_length: fn(Ptr) -> i64;
    media_player_get_state: fn(Ptr) -> i32;
    media_player_set_time: fn(Ptr,i64);
    media_player_set_pause: fn(Ptr,i32);
    media_player_set_rate: fn(Ptr,f32) -> i32;
    audio_set_volume: fn(Ptr,i32) -> i32;
    video_set_callbacks: fn(Ptr,Lock,Option<Unlock>,Option<Display>,Ptr);
    video_set_format_callbacks: fn(Ptr,Setup,Option<Clean>);
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Size {
    width: usize,
    height: usize,
    pitch: usize,
}

impl Size {
    fn preview(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        // Cap the playback texture, not the downloaded file. Respect the
        // orientation and aspect ratio, including uncommon 2K/4K widths.
        let scale = (1600. / width.max(height) as f64).min(1.);
        let dim = |v: u32| {
            ((v as f64 * scale).round() as usize)
                .max(2)
                .next_multiple_of(2)
        };
        let (width, height) = (dim(width), dim(height));
        Some(Self {
            width,
            height,
            pitch: (width * 4).next_multiple_of(32),
        })
    }
}

#[repr(C, align(32))]
#[derive(Clone, Copy)]
struct Block([u8; 32]);

struct Picture {
    size: Size,
    blocks: Vec<Block>,
}

#[derive(Clone, Default, Debug)]
pub(super) struct Status {
    pub time: i64,
    pub duration: i64,
    pub paused: bool,
    pub ended: bool,
    pub error: Option<String>,
}

#[derive(Default)]
struct Slot {
    display_size: OnceLock<(u32, u32)>,
    pause_requested: AtomicBool,
    decoded: AtomicBool,
    format: Mutex<Size>,
    spare: Mutex<Option<Box<Picture>>>,
    ready: Mutex<Option<ColorImage>>,
    status: Mutex<Status>,
}

fn guard<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

// These callbacks use a stable pointer into Native.slot, retained until
// libvlc_media_player_stop has joined the decoder and detached the media.
// VLC's RV32 format on little-endian Windows is B, G, R, unused.
unsafe extern "C" fn setup(
    opaque: *mut Ptr,
    chroma: *mut c_char,
    w: *mut u32,
    h: *mut u32,
    pitch: *mut u32,
    lines: *mut u32,
) -> u32 {
    unsafe {
        let slot = &*((*opaque).cast::<Slot>());
        // VLC can report the decoder's padded stride and height (e.g.
        // 1280x738 for a 1280x720 clip). Request the MP4 display aspect.
        let (width, height) = slot.display_size.get().copied().unwrap_or((*w, *h));
        let Some(size) = Size::preview(width, height) else {
            return 0;
        };
        *guard(&slot.format) = size;
        ptr::copy_nonoverlapping(b"RV32".as_ptr(), chroma.cast(), 4);
        *w = size.width as u32;
        *h = size.height as u32;
        *pitch = size.pitch as u32;
        *lines = size.height.next_multiple_of(32) as u32;
        1
    }
}

unsafe extern "C" fn lock(opaque: Ptr, planes: *mut Ptr) -> Ptr {
    unsafe {
        let slot = &*opaque.cast::<Slot>();
        let size = *guard(&slot.format);
        let mut picture = guard(&slot.spare)
            .take()
            .filter(|b| b.size == size)
            .unwrap_or_else(|| {
                Box::new(Picture {
                    size,
                    blocks: vec![
                        Block([0; 32]);
                        size.pitch * size.height.next_multiple_of(32) / 32
                    ],
                })
            });
        *planes = picture.blocks.as_mut_ptr().cast();
        Box::into_raw(picture).cast()
    }
}

unsafe extern "C" fn unlock(opaque: Ptr, picture: Ptr, _planes: *const Ptr) {
    unsafe {
        // No display callback is registered. Ownership of the buffer
        // returned by lock transfers back to us exactly once at unlock.
        let slot = &*opaque.cast::<Slot>();
        let pic = Box::from_raw(picture.cast::<Picture>());
        let Size {
            width,
            height,
            pitch,
        } = pic.size;
        let bytes = std::slice::from_raw_parts(pic.blocks.as_ptr().cast::<u8>(), pitch * height);
        let mut pixels = guard(&slot.ready)
            .take()
            .map(|im| im.pixels)
            .unwrap_or_else(|| Vec::with_capacity(width * height));
        pixels.clear();
        for row in bytes.chunks_exact(pitch) {
            pixels.extend(
                row[..width * 4]
                    .chunks_exact(4)
                    .map(|p| Color32::from_rgb(p[2], p[1], p[0])),
            );
        }
        *guard(&slot.spare) = Some(pic);
        *guard(&slot.ready) = Some(ColorImage {
            size: [width, height],
            pixels,
        });
        slot.decoded.store(true, Ordering::Relaxed);
    }
}

struct Native {
    vlc: Vlc,
    instance: Ptr,
    player: Ptr,
    audio_only: bool,
    slot: Option<Arc<Slot>>,
}

impl Native {
    fn new(folder: &Path, silent: bool) -> Result<Self> {
        let vlc = Vlc::load(folder)?;
        let mut options = vec![
            c"--ignore-config",
            c"--no-plugins-cache",
            c"--no-video-title-show",
            c"--no-sub-autodetect-file",
            c"--no-metadata-network-access",
            c"--quiet",
        ];
        if silent {
            options.push(c"--aout=adummy")
        }
        let options = options.iter().map(|s| s.as_ptr()).collect::<Vec<_>>();
        unsafe {
            let instance = (vlc.new)(options.len() as i32, options.as_ptr());
            if instance.is_null() {
                bail!("播放器初始化失败")
            }
            let player = (vlc.media_player_new)(instance);
            if player.is_null() {
                (vlc.release)(instance);
                bail!("无法创建播放器")
            }
            Ok(Self {
                vlc,
                instance,
                player,
                audio_only: false,
                slot: None,
            })
        }
    }

    fn stop(&mut self) {
        if self.slot.is_some() {
            unsafe {
                (self.vlc.media_player_stop)(self.player);
                (self.vlc.media_player_set_media)(self.player, ptr::null_mut());
            }
            self.slot = None;
        }
    }

    fn load(&mut self, path: &Path, slot: &Slot) -> Result<()> {
        self.stop();
        self.audio_only = path.file_name().is_some_and(|s| s == "BGM.m4a");
        if !path.is_file()
            || !self.audio_only
                && !path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("mp4"))
        {
            bail!("找不到本地媒体文件")
        }
        if !self.audio_only {
            if let Some(size) = crate::library::dimensions(path) {
                let _ = slot.display_size.set(size);
            }
        }
        let path = CString::new(path.to_string_lossy().as_bytes())?;
        unsafe {
            let v = &self.vlc;
            let m = (v.media_new_path)(self.instance, path.as_ptr());
            if m.is_null() {
                bail!("无法读取媒体文件")
            }
            if self.audio_only {
                (v.media_add_option)(m, c":no-video".as_ptr());
            }
            (v.media_player_set_media)(self.player, m);
            (v.media_release)(m);
        }
        Ok(())
    }

    fn play(&mut self, source: Source, slot: Arc<Slot>, volume: i32, rate: f32) -> Result<()> {
        match source {
            Source::File(path) => self.load(&path, &slot)?,
            Source::Repeat => {
                // VLC 3 needs stop/play after EndReached. Keep the local media
                // attached and wait for the old callbacks before swapping slots.
                let Some(previous) = self.slot.as_ref() else {
                    bail!("本条视频已关闭")
                };
                unsafe {
                    (self.vlc.media_player_stop)(self.player);
                }
                if let Some(&size) = previous.display_size.get() {
                    let _ = slot.display_size.set(size);
                }
            }
        }
        unsafe {
            let v = &self.vlc;
            let p = self.player;
            let opaque = Arc::as_ptr(&slot).cast_mut().cast();
            self.slot = Some(slot);
            (v.video_set_callbacks)(p, lock, Some(unlock), None, opaque);
            (v.video_set_format_callbacks)(p, setup, None);
            (v.audio_set_volume)(p, volume.clamp(0, 100));
            if (v.media_player_play)(p) < 0 {
                bail!("无法播放该视频")
            }
            (v.media_player_set_rate)(p, rate);
        }
        Ok(())
    }

    fn poll(&self) {
        let Some(slot) = &self.slot else { return };
        let v = &self.vlc;
        let p = self.player;
        unsafe {
            let state = (v.media_player_get_state)(p);
            let time = (v.media_player_get_time)(p).max(0);
            let duration = (v.media_player_get_length)(p).max(0);
            let pause_requested = slot.pause_requested.load(Ordering::Relaxed);
            // Pausing VLC before its first frame can leave a newly selected
            // motion page blank until the user resumes.
            if state == 3
                && pause_requested
                && (self.audio_only || slot.decoded.load(Ordering::Relaxed))
            {
                (v.media_player_set_pause)(p, 1);
            }
            let mut status = guard(&slot.status);
            status.duration = duration.max(status.duration);
            status.paused = state == 4 || pause_requested;
            if state == 6 {
                status.ended = true;
            }
            status.time = if status.ended { status.duration } else { time };
            if state == 7 {
                status.error = Some("解码失败，请尝试其他视频".to_owned())
            }
        }
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        self.stop();
        unsafe {
            (self.vlc.media_player_release)(self.player);
            (self.vlc.release)(self.instance);
        }
    }
}

enum Source {
    File(PathBuf),
    Repeat,
}

enum Command {
    Play(Source, Arc<Slot>, i32, f32),
    Still(PathBuf, Arc<Slot>),
    Pause(bool),
    Seek(i64),
    Rate(f32),
    Volume(i32),
    Stop(Sender<()>),
    Quit,
}

fn run(rx: Receiver<Command>, folder: PathBuf, silent: bool) {
    // Still pages do not require a VLC installation. Both kinds of media use
    // the same worker and slot lifetime, even when flipping pages quickly.
    let mut native: Option<Result<Native>> = None;
    loop {
        let command = match rx.recv_timeout(Duration::from_millis(55)) {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => {
                if let Some(Ok(v)) = &native {
                    v.poll()
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match command {
            Command::Quit => break,
            Command::Stop(ack) => {
                if let Some(Ok(v)) = &mut native {
                    v.stop()
                }
                let _ = ack.send(());
            }
            Command::Still(path, slot) => {
                if Arc::strong_count(&slot) == 1 {
                    continue;
                }
                if let Some(Ok(v)) = &mut native {
                    v.stop();
                }
                match super::preview::still_frame(&path, 1600) {
                    Some(frame) => *guard(&slot.ready) = Some(frame),
                    None => guard(&slot.status).error = Some("无法读取本页图片".into()),
                }
            }
            Command::Play(source, slot, volume, rate) => {
                // Rapid scrolling may have already invalidated an earlier request.
                if Arc::strong_count(&slot) == 1 {
                    continue;
                }
                let result = match native.get_or_insert_with(|| Native::new(&folder, silent)) {
                    Ok(v) => v.play(source, slot.clone(), volume, rate),
                    Err(e) => Err(anyhow::anyhow!("{e}")),
                };
                if let Err(e) = result {
                    guard(&slot.status).error = Some(e.to_string());
                }
            }
            operation => {
                if let Some(Ok(v)) = &mut native {
                    if v.slot.is_none() {
                        continue;
                    }
                    unsafe {
                        match operation {
                            Command::Pause(true) => {} // poll pauses after the first frame
                            Command::Pause(false) => (v.vlc.media_player_set_pause)(v.player, 0),
                            Command::Seek(ms) => (v.vlc.media_player_set_time)(v.player, ms),
                            Command::Volume(volume) => {
                                (v.vlc.audio_set_volume)(v.player, volume);
                            }
                            Command::Rate(rate) => {
                                (v.vlc.media_player_set_rate)(v.player, rate);
                            }
                            _ => unreachable!(),
                        }
                    }
                    v.poll()
                }
            }
        }
    }
}

pub(super) struct Engine {
    tx: Sender<Command>,
    worker: Option<JoinHandle<()>>,
    slot: Arc<Slot>,
}

impl Engine {
    pub fn new() -> Self {
        let path = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.join("vlc")))
            .unwrap_or_default();
        Self::start(path, false)
    }

    pub(super) fn start(path: PathBuf, silent: bool) -> Self {
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("video-decoder".into())
            .spawn(move || run(rx, path, silent))
            .ok();
        Self {
            tx,
            worker,
            slot: Arc::default(),
        }
    }

    pub fn play(&mut self, path: PathBuf, volume: i32, rate: f32) {
        self.schedule(Source::File(path), volume, rate, 0);
    }

    pub fn still(&mut self, path: PathBuf) {
        self.slot = Arc::default();
        if self
            .tx
            .send(Command::Still(path, self.slot.clone()))
            .is_err()
        {
            guard(&self.slot.status).error = Some("播放器线程不可用".into());
        }
    }

    pub fn repeat(&mut self, volume: i32, rate: f32) {
        self.schedule(Source::Repeat, volume, rate, self.status().duration);
    }

    fn schedule(&mut self, source: Source, volume: i32, rate: f32, duration: i64) {
        self.slot = Arc::default();
        guard(&self.slot.status).duration = duration;
        if self
            .tx
            .send(Command::Play(source, self.slot.clone(), volume, rate))
            .is_err()
        {
            guard(&self.slot.status).error = Some("播放器线程不可用".into());
        }
    }

    pub fn frame(&self) -> Option<ColorImage> {
        guard(&self.slot.ready).take()
    }
    pub fn status(&self) -> Status {
        let mut status = guard(&self.slot.status).clone();
        status.paused |= self.slot.pause_requested.load(Ordering::Relaxed);
        status
    }
    pub fn pause(&self, value: bool) {
        self.slot.pause_requested.store(value, Ordering::Relaxed);
        let _ = self.tx.send(Command::Pause(value));
    }
    pub fn seek(&self, ms: i64) {
        let _ = self.tx.send(Command::Seek(ms.max(0)));
    }
    pub fn rate(&self, rate: f32) {
        let _ = self.tx.send(Command::Rate(rate));
    }
    pub fn volume(&self, volume: i32) {
        let _ = self.tx.send(Command::Volume(volume.clamp(0, 100)));
    }
    pub fn stop(&mut self) {
        // Discard the last frame and timestamps even if the next file has
        // disappeared. A delayed callback can only publish into the old slot.
        self.slot = Arc::default();
        let (done, wait) = mpsc::channel();
        if self.tx.send(Command::Stop(done)).is_ok() {
            let _ = wait.recv_timeout(Duration::from_secs(3));
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Invalidate any unprocessed load/repeat before the join.
        self.slot = Arc::default();
        let _ = self.tx.send(Command::Quit);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_aligned_preview() {
        assert_eq!(Size::preview(0, 10), None);
        let portrait = Size::preview(2160, 3840).unwrap();
        assert_eq!((portrait.width, portrait.height), (900, 1600));
        assert_eq!(portrait.pitch % 32, 0);
        let wide = Size::preview(4064, 1024).unwrap();
        assert!(wide.height < 500 && wide.width == 1600);
    }

    #[test]
    fn video_output_uses_pitch_and_correct_color_order() {
        let slot = Slot::default();
        let mut opaque = (&slot as *const Slot).cast_mut().cast();
        let (mut w, mut h, mut pitch, mut lines) = (4, 2, 0, 0);
        let mut chroma = [0_i8; 4];
        unsafe {
            assert_eq!(
                setup(
                    &mut opaque,
                    chroma.as_mut_ptr(),
                    &mut w,
                    &mut h,
                    &mut pitch,
                    &mut lines
                ),
                1
            );
            assert_eq!((pitch, lines), (32, 32));
            let mut plane = ptr::null_mut();
            let picture = lock(opaque, &mut plane);
            assert_eq!(plane as usize % 32, 0);
            ptr::copy_nonoverlapping([7, 17, 23, 0].as_ptr(), plane.cast::<u8>().add(32), 4);
            unlock(opaque, picture, &plane);
        }
        let frame = guard(&slot.ready).take().unwrap();
        assert_eq!(frame.size, [4, 2]);
        assert_eq!(frame.pixels[4], Color32::from_rgb(23, 17, 7));
    }

    #[test]
    #[ignore = "Requires an isolated synthetic MP4 and packaged 64-bit LibVLC"]
    fn decode_local_file() {
        let folder = PathBuf::from(std::env::var_os("TEST_VLC").unwrap());
        let path = PathBuf::from(std::env::var_os("TEST_VIDEO").unwrap());
        let mut engine = Engine::start(folder, true);
        let wait_until = |engine: &Engine, predicate: fn(&Status) -> bool| {
            let start = std::time::Instant::now();
            loop {
                let status = engine.status();
                assert!(status.error.is_none(), "{:?}", status.error);
                if predicate(&status) {
                    break status;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(4),
                    "Playback control timed out: {status:?}"
                );
                thread::sleep(Duration::from_millis(20));
            }
        };
        for i in 0..2 {
            engine.play(path.clone(), 0, 1.);
            let start = std::time::Instant::now();
            loop {
                let s = engine.status();
                assert!(s.error.is_none(), "{:?}", s.error);
                if let Some(frame) = engine.frame() {
                    if let Some((w, h)) = crate::library::dimensions(&path) {
                        let preview = Size::preview(w, h).unwrap();
                        assert_eq!(frame.size, [preview.width, preview.height]);
                    }
                    assert!(frame
                        .pixels
                        .iter()
                        .any(|c| c.r() > 20 || c.b() > 20 || c.g() > 20));
                    eprintln!("Decoded {:?}", frame.size);
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(8),
                    "No video frame: {s:?}"
                );
                thread::sleep(Duration::from_millis(16));
            }
            if i == 0 {
                let playing = wait_until(&engine, |s| s.duration > 0 && s.time > 0);
                engine.pause(true);
                wait_until(&engine, |s| s.paused);
                engine.seek(playing.duration / 2);
                engine.rate(1.5);
                engine.pause(false);
                let after = wait_until(&engine, |s| !s.paused && s.time >= s.duration / 2);
                eprintln!(
                    "Resumed after seek at {} / {} ms",
                    after.time, after.duration
                );
            }
            engine.stop();
            assert!(engine.frame().is_none());
            assert_eq!(engine.status().duration, 0);
        }
    }
}
