//! 视频/音频播放（非 Windows：Linux / macOS）：调用系统 GStreamer 解码与出声。
//!
//! 明文不落盘，也不整份进内存：播放器只要求一个 `Source`，读到哪解密到哪，
//! 内存里始终只有一个几 MB 的滚动窗口，因此文件多大都能播。
//! 解码器和音频输出都用系统组件（GStreamer 及已装插件），不引入 FFmpeg 链接库；
//! 格式支持取决于系统装了哪些 GStreamer 插件（常见格式装
//! gstreamer1.0-plugins-base / -good / -bad / -ugly / libav 即可）。

#[cfg(windows)]
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(windows)]
use std::time::{Duration, Instant};

#[cfg(windows)]
use windows::core::{implement, HRESULT, PWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL, E_POINTER, STG_E_INVALIDFUNCTION, S_OK};
#[cfg(windows)]
use windows::Win32::Media::Audio::{
    waveOutClose, waveOutGetPosition, waveOutOpen, waveOutPause, waveOutPrepareHeader,
    waveOutReset, waveOutRestart, waveOutUnprepareHeader, waveOutWrite, CALLBACK_NULL, HWAVEOUT,
    WAVEFORMATEX, WAVEHDR, WAVE_MAPPER, WHDR_DONE,
};
#[cfg(windows)]
use windows::Win32::Media::MediaFoundation::*;
#[cfg(windows)]
use windows::Win32::Media::{MMTIME, MMTIME_0, TIME_SAMPLES};
#[cfg(windows)]
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0};
#[cfg(windows)]
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, ISequentialStream_Impl, IStream, IStream_Impl,
    COINIT_MULTITHREADED, LOCKTYPE, STATFLAG, STATSTG, STGC, STGM_READ, STGTY_STREAM, STREAM_SEEK,
    STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
#[cfg(windows)]
use windows::Win32::System::Variant::VT_I8;

#[cfg(windows)]
const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
#[cfg(windows)]
const FIRST_AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
#[cfg(windows)]
const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
#[cfg(windows)]
const MEDIA_SOURCE: u32 = MF_SOURCE_READER_MEDIASOURCE.0 as u32;
#[cfg(windows)]
const FLAG_EOS: u32 = MF_SOURCE_READERF_ENDOFSTREAM.0 as u32;
#[cfg(windows)]
const FLAG_TYPE_CHANGED: u32 = MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32;

/// 一帧解码好的画面（RGBA8，行紧凑排列）。
pub struct Frame {
    pub pts_ms: u64,
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

/// 按需提供明文字节的数据源。实现方负责解密，播放器只按偏移索取。
///
/// 有了它，播放 5 GB 的视频和播放 5 MB 的视频占用同样的内存：解码器读到哪，
/// 就解到哪，读过的窗口随即被下一段覆盖。
pub trait Source: Send + Sync + 'static {
    /// 明文总长度（字节）。
    fn size(&self) -> u64;
    /// 从 `offset` 开始最多填满 `buf`，返回实际写入的字节数；已到末尾返回 0。
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, String>;
}

/// UI 与解码线程共享的状态。
pub struct Shared {
    paused: AtomicBool,
    stop: AtomicBool,
    /// 待处理的跳转位置（毫秒），-1 表示没有请求。
    seek_ms: AtomicI64,
    pos_ms: AtomicU64,
    duration_ms: AtomicU64,
    ended: AtomicBool,
    error: Mutex<Option<String>>,
    latest: Mutex<Option<Arc<Frame>>>,
    size: Mutex<(usize, usize)>,
    /// 文件里有没有视频轨。false 就是纯音频（mp3/m4a/flac/wav…）。
    has_video: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        Self {
            paused: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            seek_ms: AtomicI64::new(-1),
            pos_ms: AtomicU64::new(0),
            duration_ms: AtomicU64::new(0),
            ended: AtomicBool::new(false),
            error: Mutex::new(None),
            latest: Mutex::new(None),
            size: Mutex::new((0, 0)),
            has_video: AtomicBool::new(false),
        }
    }
}

/// 一个正在播放的视频。Drop 时通知解码线程退出。
pub struct Player {
    sh: Arc<Shared>,
}

impl Player {
    /// 用一个按需解密的数据源开播。返回后线程在后台解码。
    pub fn open(src: Arc<dyn Source>) -> Self {
        let sh = Arc::new(Shared::new());
        let bg = Arc::clone(&sh);
        std::thread::Builder::new()
            .name("video-decode".into())
            .spawn(move || decode_loop(src, bg))
            .ok();
        Self { sh }
    }

    pub fn position_ms(&self) -> u64 {
        self.sh.pos_ms.load(Ordering::Relaxed)
    }

    pub fn duration_ms(&self) -> u64 {
        self.sh.duration_ms.load(Ordering::Relaxed)
    }

    pub fn size(&self) -> (usize, usize) {
        *self.sh.size.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 有没有视频轨。false 表示纯音频：没有画面，只有底部控制条。
    pub fn has_video(&self) -> bool {
        self.sh.has_video.load(Ordering::Relaxed)
    }

    pub fn is_paused(&self) -> bool {
        self.sh.paused.load(Ordering::Relaxed)
    }

    pub fn is_ended(&self) -> bool {
        self.sh.ended.load(Ordering::Relaxed)
    }

    pub fn error(&self) -> Option<String> {
        self.sh
            .error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_paused(&self, paused: bool) {
        self.sh.paused.store(paused, Ordering::Relaxed);
    }

    pub fn toggle_paused(&self) {
        let p = !self.is_paused();
        self.set_paused(p);
    }

    pub fn seek_ms(&self, ms: u64) {
        self.sh.seek_ms.store(ms as i64, Ordering::Relaxed);
        // 跳转后立刻把位置显示改过去，等解码线程真正追上
        self.sh.pos_ms.store(ms, Ordering::Relaxed);
        self.sh.ended.store(false, Ordering::Relaxed);
        // 丢掉跳转前缓存的帧，否则界面上会先闪一下旧画面
        *self.sh.latest.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// 取当前该显示的一帧（取走后不再重复给，避免每帧重建纹理）。
    pub fn take_frame(&self) -> Option<Arc<Frame>> {
        let mut g = self.sh.latest.lock().unwrap_or_else(|e| e.into_inner());
        g.take()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.sh.stop.store(true, Ordering::Relaxed);
    }
}

// ───────────────────────── 非 Windows 播放后端：GStreamer ─────────────────────────
//
// 设计要点：
//   · 数据流：appsrc(random-access) ← Source::read_at（4 MB 滚动解密窗口），
//     decodebin 负责解容器/自动挑解码器，视频经 videoconvert 转 RGBA 后进 appsink，
//     音频经 audioconvert/resample 直接进系统音频输出。明文只在内存里。
//   · 定位：把 seek 请求转成管线 seek；appsrc 的 seek-data 回调把读游标挪到字节偏移。
//   · 失败时给可照着做的提示（缺插件 / 无声卡等），不改动 Player 对外接口。

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::{AppSink, AppSinkCallbacks, AppSrc, AppSrcCallbacks, AppStreamType};

const FEED_CHUNK: usize = 256 * 1024;

fn dbg_on() -> bool {
    std::env::var_os("XV_GST_DEBUG").is_some()
}
macro_rules! gdbg { ($($t:tt)*) => { if dbg_on() { eprintln!("[gst] {}", format!($($t)*)); } }; }

fn decode_loop(src: Arc<dyn Source>, sh: Arc<Shared>) {
    if let Err(msg) = run_gst(src, sh.clone()) {
        fail(&sh, &msg);
    }
}

fn fail(sh: &Shared, msg: &str) {
    *sh.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.to_string());
    sh.ended.store(true, Ordering::Relaxed);
}

/// appsrc 推送游标：pos 是明文里的字节偏移，eos 表示已把结尾推给管线。
struct Feed {
    pos: u64,
    eos: bool,
}

fn make_el(name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(name).build().map_err(|_| {
        format!(
            "系统缺少 GStreamer 组件「{name}」。请安装 gstreamer1.0-plugins-base / -good 等插件包后再试"
        )
    })
}

fn make_audio_sink(name: &str) -> Result<gst::Element, String> {
    let el = make_el(name)?;
    if name == "fakesink" {
        // 没有声卡时静音走完时间线：sync=true 让音轨按真实时间推进，
        // 纯音频文件才不会瞬间“播完”，也能给视频当节拍器。
        let _ = el.set_property("sync", true);
    }
    Ok(el)
}

/// 试一下系统音频输出能不能打开（云主机/无声卡机器上一般打不开）。
/// 能打开就用真声卡，打不开就退回 fakesink 静音，画面照常播。
fn audio_output_available() -> bool {
    let (Ok(src), Ok(sink)) = (make_el("audiotestsrc"), make_el("autoaudiosink")) else {
        return false;
    };
    let pipe = gst::Pipeline::new();
    if pipe.add(&src).is_err() || pipe.add(&sink).is_err() || src.link(&sink).is_err() {
        let _ = pipe.set_state(gst::State::Null);
        return false;
    }
    let _ = src.set_property("volume", 0.0f64);
    let _ = src.set_property("num-buffers", 1i32);
    if pipe.set_state(gst::State::Paused).is_err() {
        let _ = pipe.set_state(gst::State::Null);
        return false;
    }
    let mut ok = false;
    if let Some(bus) = pipe.bus() {
        let t0 = std::time::Instant::now();
        loop {
            match bus.timed_pop(Some(gst::ClockTime::from_mseconds(120))) {
                Some(msg) => match msg.view() {
                    gst::MessageView::AsyncDone(_) => {
                        ok = true;
                        break;
                    }
                    gst::MessageView::Error(_) => break,
                    _ => {}
                },
                None => {
                    if t0.elapsed().as_millis() > 1500 {
                        ok = pipe.current_state() == gst::State::Paused;
                        break;
                    }
                }
            }
            if t0.elapsed().as_millis() > 2500 {
                break;
            }
        }
    }
    let _ = pipe.set_state(gst::State::Null);
    ok
}

/// 把 GStreamer 的英文报错翻成能照着做的中文提示。
fn friendly_error(err: &gst::glib::Error) -> String {
    let m = err.message();
    let lower = m.to_ascii_lowercase();
    if lower.contains("missing a plug-in") || lower.contains("missing plugin") {
        return "系统缺少能解码这个格式的 GStreamer 插件。请安装 gstreamer1.0-plugins-good / -bad / -ugly 或 gstreamer1.0-libav 后再试".into();
    }
    if lower.contains("audio device") || lower.contains("Could not open audio".to_ascii_lowercase().as_str()) {
        return "打不开系统的音频输出设备（可加装 gstreamer1.0-alsa / pulsesink 或改用导出后播放）".into();
    }
    format!("播放失败：{m}")
}

/// 处理一个 appsink 样本：解出 RGBA 放进 Shared，界面下一帧就能显示。
fn handle_sample(sample: gst::Sample, sh: &Arc<Shared>) -> Result<gst::FlowSuccess, gst::FlowError> {
    let Some(caps) = sample.caps() else {
        return Ok(gst::FlowSuccess::Ok);
    };
    let Some(st) = caps.structure(0) else {
        return Ok(gst::FlowSuccess::Ok);
    };
    let (Ok(w), Ok(h)) = (st.get::<i32>("width"), st.get::<i32>("height")) else {
        return Ok(gst::FlowSuccess::Ok);
    };
    if w <= 0 || h <= 0 {
        return Ok(gst::FlowSuccess::Ok);
    }
    let (w, h) = (w as usize, h as usize);
    let Some(buf) = sample.buffer() else {
        return Ok(gst::FlowSuccess::Ok);
    };
    let pts_ms = buf.pts().map(|t| t.mseconds()).unwrap_or(0);
    let Ok(map) = buf.map_readable() else {
        return Ok(gst::FlowSuccess::Ok);
    };
    let data = map.as_slice();
    let n = w.saturating_mul(h).saturating_mul(4);
    if data.len() < n {
        return Ok(gst::FlowSuccess::Ok);
    }
    gdbg!("frame {}x{} pts={}ms", w, h, pts_ms);
    let rgba = data[..n].to_vec();
    *sh.size.lock().unwrap_or_else(|e| e.into_inner()) = (w, h);
    sh.has_video.store(true, Ordering::Relaxed);
    *sh.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Frame {
        pts_ms,
        w,
        h,
        rgba,
    }));
    Ok(gst::FlowSuccess::Ok)
}

/// 正式播放：取下一个样本（阻塞等新帧）。
fn pull_frame(sink: &AppSink, sh: &Arc<Shared>) -> Result<gst::FlowSuccess, gst::FlowError> {
    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
    handle_sample(sample, sh)
}

/// 预卷 / 暂停定位后：取“当前这一帧”。注意必须用 pull_preroll，
/// 在 new_preroll 里调 pull_sample 会等一个永远不会来的新帧而卡死。
fn pull_preroll(sink: &AppSink, sh: &Arc<Shared>) -> Result<gst::FlowSuccess, gst::FlowError> {
    match sink.pull_preroll() {
        Ok(sample) => handle_sample(sample, sh),
        Err(_) => Ok(gst::FlowSuccess::Ok),
    }
}

/// 在某条支路的输出端监听 EOS 事件。
///
/// 为什么不用总线的 EOS 消息：管线里没接数据的那个 sink（比如纯音频文件时的
/// 视频 appsink、纯视频文件时的音频 sink）收不到 EOS，GstPipeline 就一直
/// 不发 EOS 消息。直接在真正过数据的 sink 上截 EOS 事件最稳。
fn watch_eos(el: &gst::Element, sh: &Arc<Shared>) {
    let Some(pad) = el.static_pad("sink") else {
        return;
    };
    let sh = sh.clone();
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_pad, info| {
        if let Some(ev) = info.event() {
            if ev.type_() == gst::EventType::Eos {
                gdbg!("EOS event received");
                sh.ended.store(true, Ordering::Relaxed);
                let d = sh.duration_ms.load(Ordering::Relaxed);
                if d > 0 {
                    sh.pos_ms.store(d, Ordering::Relaxed);
                }
            }
        }
        gst::PadProbeReturn::Ok
    });
}

fn run_gst(src: Arc<dyn Source>, sh: Arc<Shared>) -> Result<(), String> {
    gst::init().map_err(|e| format!("GStreamer 初始化失败：{}", e.message()))?;

    // ── 音频输出：有声卡用 autoaudiosink；没有就 fakesink 静音（画面照常）──
    let audio_sink = match std::env::var("XVAULT_GST_AUDIOSINK").ok().filter(|s| !s.is_empty()) {
        Some(name) => make_audio_sink(&name)?,
        None if audio_output_available() => make_audio_sink("autoaudiosink")?,
        None => make_audio_sink("fakesink")?,
    };
    gdbg!("audio sink = {}", audio_sink.factory().map(|f| f.name().to_string()).unwrap_or_default());

    // ── 元件 ──
    let pipeline = gst::Pipeline::new();
    let appsrc_el = make_el("appsrc")?;
    let appsrc = appsrc_el
        .clone()
        .downcast::<AppSrc>()
        .map_err(|_| "appsrc 类型不符".to_string())?;
    let decodebin = make_el("decodebin")?;

    let v_queue = make_el("queue")?;
    let v_convert = make_el("videoconvert")?;
    let v_sink_el = gst::ElementFactory::make("appsink")
        .name("xv-video-sink")
        .property("sync", true)
        .property("max-buffers", 2u32)
        .property("drop", true)
        .property("enable-last-sample", false)
        // 音频文件没有视频缓冲可预卷：不让管线等这个 appsink，
        // 否则纯音频（mp3/flac…）会一直卡在预卷阶段。
        .property("async", false)
        .build()
        .map_err(|_| "创建视频输出失败".to_string())?;
    let v_sink = v_sink_el
        .clone()
        .downcast::<AppSink>()
        .map_err(|_| "appsink 类型不符".to_string())?;
    let v_caps = gst::Caps::builder("video/x-raw")
        .field("format", "RGBA")
        .build();
    v_sink.set_caps(Some(&v_caps));

    let a_queue = make_el("queue")?;
    let a_convert = make_el("audioconvert")?;
    let a_resample = make_el("audioresample")?;

    for el in [
        &appsrc_el,
        &decodebin,
        &v_queue,
        &v_convert,
        &v_sink_el,
        &a_queue,
        &a_convert,
        &a_resample,
        &audio_sink,
    ] {
        pipeline
            .add(el)
            .map_err(|e| format!("组装播放管线失败：{e}"))?;
    }
    appsrc_el
        .link(&decodebin)
        .map_err(|e| format!("连接解码器失败：{e}"))?;
    gst::Element::link_many([&v_queue, &v_convert, &v_sink_el])
        .map_err(|e| format!("连接视频支路失败：{e}"))?;
    gst::Element::link_many([&a_queue, &a_convert, &a_resample, &audio_sink])
        .map_err(|e| format!("连接音频支路失败：{e}"))?;

    // decodebin 的出口 pad 是运行时才出现的：按类型接到视频/音频支路，字幕等一律忽略
    {
        let v_queue = v_queue.clone();
        let a_queue = a_queue.clone();
        let sh2 = sh.clone();
        decodebin.connect_pad_added(move |_bin, pad| {
            let media = pad
                .current_caps()
                .or_else(|| Some(pad.query_caps(None)))
                .and_then(|c| c.structure(0).map(|s| s.name().to_string()))
                .unwrap_or_default();
            gdbg!("pad-added: {media}");
            let target = if media.starts_with("video/") {
                &v_queue
            } else if media.starts_with("audio/") {
                &a_queue
            } else {
                return;
            };
            if let Some(sinkpad) = target.static_pad("sink") {
                if let Err(e) = pad.link(&sinkpad) {
                    fail(&sh2, &format!("连接「{media}」支路失败：{e}"));
                }
            }
        });
    }

    // EOS 监听：音频输出和视频 appsink 两边哪个收到 EOS 都算播完
    watch_eos(&audio_sink, &sh);
    watch_eos(&v_sink_el, &sh);

    // 视频出帧回调（正式播放走 new_sample，暂停定位后的首帧走 new_preroll）
    {
        let sh_s = sh.clone();
        let sh_p = sh.clone();
        v_sink.set_callbacks(
            AppSinkCallbacks::builder()
                .new_sample(move |sink| pull_frame(sink, &sh_s))
                .new_preroll(move |sink| pull_preroll(sink, &sh_p))
                .build(),
        );
    }

    // appsrc 回调：need_data 时按游标往管线里推密文解出来的明文块；seek 时挪游标
    let feed = Arc::new(Mutex::new(Feed { pos: 0, eos: false }));
    {
        let feed_nd = feed.clone();
        let feed_sd = feed.clone();
        let src_nd = src.clone();
        let sh_nd = sh.clone();
        appsrc.set_callbacks(
            AppSrcCallbacks::builder()
                .need_data(move |appsrc, len| {
                    // 拉模式下游按精确字节数取数据：每次只推它要的长度（0 表示“有多少给多少”）
                    let want = if len > 0 { len as usize } else { FEED_CHUNK };
                    let want = want.min(4 * 1024 * 1024);
                    let mut f = feed_nd.lock().unwrap_or_else(|e| e.into_inner());
                    if f.eos {
                        return;
                    }
                    let pos = f.pos;
                    gdbg!("need_data at {pos} len={len}");
                    let mut buf = vec![0u8; want];
                    match src_nd.read_at(pos, &mut buf) {
                        Ok(0) => {
                            f.eos = true;
                            let _ = appsrc.end_of_stream();
                        }
                        Ok(n) => {
                            buf.truncate(n);
                            f.pos += n as u64;
                            let r = appsrc.push_buffer(gst::Buffer::from_slice(buf));
                            gdbg!("pushed {n} -> {:?}", r);
                            // 拉模式下读到最后一块就要立刻打 EOS 标记，
                            // 否则解复用器等到文件尾也不会自己“猜”出结束
                            if f.pos >= src_nd.size() {
                                f.eos = true;
                                let _ = appsrc.end_of_stream();
                                gdbg!("eof reached, eos sent");
                            }
                        }
                        Err(e) => {
                            f.eos = true;
                            *sh_nd.error.lock().unwrap_or_else(|x| x.into_inner()) =
                                Some(format!("读取文件失败：{e}"));
                            sh_nd.ended.store(true, Ordering::Relaxed);
                            let _ = appsrc.end_of_stream();
                        }
                    }
                })
                .seek_data(move |_appsrc, offset| {
                    gdbg!("seek_data {offset}");
                    let mut f = feed_sd.lock().unwrap_or_else(|e| e.into_inner());
                    f.pos = offset;
                    f.eos = false;
                    true
                })
                .build(),
        );
    }
    appsrc.set_format(gst::Format::Bytes);
    appsrc.set_stream_type(AppStreamType::RandomAccess);
    appsrc.set_is_live(false);
    appsrc.set_max_bytes(2 * 1024 * 1024);
    appsrc.set_block(false);
    appsrc.set_size(src.size() as i64);

    // ── 预卷：先切到 PAUSED，等首帧/首段音频就绪（或报错）──
    pipeline
        .set_state(gst::State::Paused)
        .map_err(|_| "无法启动解码器（GStreamer 状态切换失败）".to_string())?;
    let bus = pipeline
        .bus()
        .ok_or_else(|| "取不到 GStreamer 管线消息".to_string())?;

    let t0 = std::time::Instant::now();
    let mut ready = false;
    while t0.elapsed().as_millis() < 15_000 {
        if sh.stop.load(Ordering::Relaxed) {
            let _ = pipeline.set_state(gst::State::Null);
            return Ok(());
        }
        let Some(msg) = bus.timed_pop(Some(gst::ClockTime::from_mseconds(100))) else {
            continue;
        };
        gdbg!("preroll msg {:?}", msg.type_());
        match msg.view() {
            gst::MessageView::AsyncDone(_) | gst::MessageView::Eos(_) => {
                ready = true;
                break;
            }
            gst::MessageView::Error(e) => {
                let err = friendly_error(&e.error());
                gdbg!("preroll error: {err}");
                let _ = pipeline.set_state(gst::State::Null);
                return Err(err);
            }
            gst::MessageView::Warning(w) => {
                gdbg!("warning: {:?} / {:?}", w.error(), w.debug());
            }
            _ => {}
        }
    }
    gdbg!("preroll ready={ready} dur={:?}", pipeline.query_duration::<gst::ClockTime>());
    if !ready {
        let _ = pipeline.set_state(gst::State::Null);
        return Err("打开超时：解码器没有响应".into());
    }

    if let Some(d) = pipeline.query_duration::<gst::ClockTime>() {
        sh.duration_ms.store(d.mseconds(), Ordering::Relaxed);
    }
    pipeline
        .set_state(gst::State::Playing)
        .map_err(|_| "无法开始播放".to_string())?;

    // ── 控制循环：看消息（EOS/错误）、响应暂停与定位、刷新进度 ──
    let mut paused_now = false;
    loop {
        if sh.stop.load(Ordering::Relaxed) {
            break;
        }
        while let Some(msg) = bus.pop() {
            gdbg!("loop msg {:?}", msg.type_());
            match msg.view() {
                gst::MessageView::Eos(_) => {
                    sh.ended.store(true, Ordering::Relaxed);
                    let d = sh.duration_ms.load(Ordering::Relaxed);
                    if d > 0 {
                        sh.pos_ms.store(d, Ordering::Relaxed);
                    }
                }
                gst::MessageView::Error(e) => {
                    let err = friendly_error(&e.error());
                    let _ = pipeline.set_state(gst::State::Null);
                    return Err(err);
                }
                _ => {}
            }
        }

        // 暂停 / 继续
        let want_pause = sh.paused.load(Ordering::Relaxed);
        if want_pause != paused_now {
            let st = if want_pause {
                gst::State::Paused
            } else {
                gst::State::Playing
            };
            let _ = pipeline.set_state(st);
            paused_now = want_pause;
        }

        // 定位
        let sk = sh.seek_ms.swap(-1, Ordering::Relaxed);
        if sk >= 0 {
            {
                let mut f = feed.lock().unwrap_or_else(|e| e.into_inner());
                // 播到结尾后再点播放：先清掉“已到 EOS”的标记，让 appsrc 重新接受数据
                if f.eos {
                    f.eos = false;
                }
            }
            let _ = pipeline.seek_simple(
                gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                gst::ClockTime::from_mseconds(sk as u64),
            );
            sh.ended.store(false, Ordering::Relaxed);
            sh.pos_ms.store(sk as u64, Ordering::Relaxed);
            // 暂停态定位后要重新预卷出首帧
            if paused_now {
                let _ = pipeline.set_state(gst::State::Paused);
            }
        }

        // 进度 / 时长
        if !sh.ended.load(Ordering::Relaxed) {
            if let Some(p) = pipeline.query_position::<gst::ClockTime>() {
                sh.pos_ms.store(p.mseconds(), Ordering::Relaxed);
            }
        }
        if sh.duration_ms.load(Ordering::Relaxed) == 0 {
            if let Some(d) = pipeline.query_duration::<gst::ClockTime>() {
                sh.duration_ms.store(d.mseconds(), Ordering::Relaxed);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }

    let _ = pipeline.set_state(gst::State::Null);
    Ok(())
}
