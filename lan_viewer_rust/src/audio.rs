use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, IAudioCaptureClient, IAudioClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEXTENSIBLE, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};

struct AudioChunk {
    seq: i32,
    wav: Vec<u8>,
}

struct AudioInner {
    seq: i32,
    info: String,
    error: String,
    chunks: VecDeque<AudioChunk>,
}

pub struct AudioState {
    inner: Mutex<AudioInner>,
}

impl AudioState {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(AudioInner {
                seq: 0,
                info: String::new(),
                error: String::new(),
                chunks: VecDeque::new(),
            }),
        }
    }

    fn set_info(&self, info: String) {
        if let Ok(mut g) = self.inner.lock() {
            g.info = info;
            g.error.clear();
        }
    }

    fn set_error(&self, err: String) {
        eprintln!("[audio] {err}");
        if let Ok(mut g) = self.inner.lock() {
            g.error = err;
        }
    }

    fn push(&self, wav: Vec<u8>) {
        if let Ok(mut g) = self.inner.lock() {
            g.seq += 1;
            let seq = g.seq;
            g.chunks.push_back(AudioChunk { seq, wav });
            while g.chunks.len() > 8 {
                g.chunks.pop_front();
            }
        }
    }

    pub fn snapshot(&self) -> (i32, String, String) {
        if let Ok(g) = self.inner.lock() {
            (g.seq, g.info.clone(), g.error.clone())
        } else {
            (0, String::new(), String::new())
        }
    }

    pub fn get_chunk(&self, seq: i32) -> Option<(i32, Vec<u8>)> {
        let g = self.inner.lock().ok()?;
        if g.chunks.is_empty() {
            return None;
        }
        if seq < 0 {
            let last = g.chunks.back().unwrap();
            return Some((last.seq, last.wav.clone()));
        }
        for c in g.chunks.iter() {
            if c.seq == seq + 1 {
                return Some((c.seq, c.wav.clone()));
            }
        }
        let last = g.chunks.back().unwrap();
        if last.seq > seq + 1 {
            return Some((last.seq, last.wav.clone()));
        }
        None
    }
}

fn build_wav(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36u32 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&sample_rate.to_le_bytes());
    b.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

pub fn start_audio_capture(state: Arc<AudioState>) {
    thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if let Err(e) = audio_loop(&state) {
                state.set_error(format!("{e}"));
            }
        }
    });
}

unsafe fn audio_loop(state: &Arc<AudioState>) -> windows::core::Result<()> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| {
                state.set_error(format!("endpoint {}", e.code().0));
                e
            })?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let fmt_ptr = client.GetMixFormat()?;
        if fmt_ptr.is_null() {
            state.set_error("mixformat null".to_string());
            return Ok(());
        }
        let fmt = *fmt_ptr;
        let mut tag = fmt.wFormatTag;
        let ch = fmt.nChannels;
        let rate = fmt.nSamplesPerSec;
        let bits = fmt.wBitsPerSample;
        if tag == 0xFFFE {
            let ext = *(fmt_ptr as *const WAVEFORMATEXTENSIBLE);
            tag = ext.SubFormat.data1 as u16;
        }
        let is_float = tag == 3;
        if rate == 0 || ch == 0 {
            state.set_error("bad format".to_string());
            CoTaskMemFree(Some(fmt_ptr as *const c_void));
            return Ok(());
        }
        let init = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            10_000_000,
            0,
            fmt_ptr,
            None,
        );
        CoTaskMemFree(Some(fmt_ptr as *const c_void));
        if let Err(e) = init {
            state.set_error(format!(
                "init 0x{:X} rate={} ch={} bits={} tag={}",
                e.code().0,
                rate,
                ch,
                bits,
                tag
            ));
            return Ok(());
        }
        let capture: IAudioCaptureClient = client.GetService()?;
        if let Err(e) = client.Start() {
            state.set_error(format!("start 0x{:X}", e.code().0));
            return Ok(());
        }
        let info = format!(
            "{}Hz {}ch {}bit {}",
            rate,
            ch,
            bits,
            if is_float { "float" } else { "pcm" }
        );
        eprintln!("[audio] AUDIO_OK {info}");
        state.set_info(info);

        let mut acc: Vec<i16> = Vec::with_capacity(32768);
        let mut pos: f64 = 0.0;
        let step = rate as f64 / 16000.0;
        let bps = ((bits / 8).max(2)) as usize;
        let frame_bytes = ch as usize * bps;

        loop {
            loop {
                let packet = match capture.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(_) => break,
                };
                if packet == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                let mut dpos: u64 = 0;
                let mut qpos: u64 = 0;
                let br = capture.GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut flags,
                    Some(&mut dpos),
                    Some(&mut qpos),
                );
                if br.is_err() {
                    break;
                }
                if frames > 0 && !data.is_null() {
                    let count = frames as f64;
                    let silent = (flags & 2) != 0;
                    while pos < count {
                        let f = pos as usize;
                        let mut mono: f32 = 0.0;
                        if !silent {
                            for c in 0..ch as usize {
                                let off = f * frame_bytes + c * bps;
                                let v = if is_float && bps == 4 {
                                    std::ptr::read_unaligned(data.add(off) as *const f32)
                                } else if bps == 2 {
                                    std::ptr::read_unaligned(data.add(off) as *const i16) as f32
                                        / 32768.0
                                } else if bps == 4 {
                                    std::ptr::read_unaligned(data.add(off) as *const i32) as f32
                                        / 2147483648.0
                                } else {
                                    0.0
                                };
                                mono += v;
                            }
                            mono /= ch as f32;
                        }
                        mono = mono.clamp(-1.0, 1.0);
                        acc.push((mono * 32767.0).round() as i16);
                        pos += step;
                    }
                    pos -= count;
                    if pos < 0.0 {
                        pos = 0.0;
                    }
                }
                let _ = capture.ReleaseBuffer(frames);
                if frames == 0 {
                    break;
                }
            }
            while acc.len() >= 4000 {
                let arr: Vec<i16> = acc.drain(..4000).collect();
                let wav = build_wav(&arr, 16000);
                state.push(wav);
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}
