//! Bit-perfect output: Windows hands the whole sound device over (WASAPI's exclusive mode), set to
//! the song's own rate, and gets its samples as they were decoded. Other programs are silent meanwhile.
use anyhow::{Context, Result, bail};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
        mpsc::{Sender, channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Media::{
            Audio::{
                AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED,
                AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, IAudioClient, IAudioRenderClient,
                IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
                eConsole, eRender,
            },
            KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE},
        },
        System::{
            Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize},
            Threading::{
                CreateEventW, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL, WaitForSingleObject,
            },
        },
    },
    core::PCWSTR,
};

/// How samples are written: bytes each, and the bits that count.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub bytes: usize,
    pub bits: u16,
}

/// The roomiest first: a smaller song loses nothing in a bigger one.
const SHAPES: [Shape; 4] = [
    Shape { bytes: 4, bits: 32 },
    Shape { bytes: 4, bits: 24 },
    Shape { bytes: 3, bits: 24 },
    Shape { bytes: 2, bits: 16 },
];

#[derive(Default)]
struct Knobs {
    stop: AtomicBool,
    paused: AtomicBool,
    volume: AtomicU32,
}

/// How long a pause may be before other programs get the device back.
const LET_GO: Duration = Duration::from_secs(2);

pub type Samples = Box<dyn Iterator<Item = f32> + Send>;

pub struct Exclusive {
    knobs: Arc<Knobs>,
    thread: Option<JoinHandle<()>>,
    start: Option<Sender<Samples>>,
    pub shape: Shape,
}

impl Drop for Exclusive {
    fn drop(&mut self) {
        self.knobs.stop.store(true, Relaxed);
        self.start = None;
        // The next song can't have the device before this one lets go.
        if let Some(t) = self.thread.take() {
            _ = t.join();
        }
    }
}

/// A sample as the device takes it. Whole numbers of up to 24 bits come back exactly as they were.
pub fn pack(sample: f32, shape: Shape, out: &mut [u8]) {
    let top = (1i64 << (shape.bits - 1)) as f64;
    let v = (sample as f64 * top).round().clamp(-top, top - 1.0) as i64;
    let v = (v << (shape.bytes * 8 - shape.bits as usize)) as i32;
    out.copy_from_slice(&v.to_le_bytes()[..shape.bytes]);
}

fn format(rate: u32, channels: u16, shape: Shape) -> WAVEFORMATEXTENSIBLE {
    let align = channels * shape.bytes as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * align as u32,
            nBlockAlign: align,
            wBitsPerSample: shape.bytes as u16 * 8,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: shape.bits },
        // Front left and right, or the usual places for more.
        dwChannelMask: match channels {
            1 => 4,
            2 => 3,
            4 => 0x33,
            6 => 0x3F,
            8 => 0x63F,
            n => (1 << n) - 1,
        },
        SubFormat: KSDATAFORMAT_SUBTYPE_PCM,
    }
}

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: made by CreateEventW and closed once.
        unsafe { _ = CloseHandle(self.0) };
    }
}

struct Device {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: Event,
    frames: u32,
    shape: Shape,
}

impl Device {
    /// SAFETY: COM must be running on this thread, and outlive what's returned.
    unsafe fn open(rate: u32, channels: u16) -> Result<Device> {
        unsafe {
            let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = all.GetDefaultAudioEndpoint(eRender, eConsole).context("No sound device")?;
            let mut client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let fits = |s: &Shape| {
                let f = format(rate, channels, *s);
                client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, (&raw const f).cast(), None).is_ok()
            };
            let Some(shape) = SHAPES.into_iter().find(fits) else {
                bail!("The sound device doesn't take {} kHz as it is", rate as f32 / 1000.0)
            };
            let f = format(rate, channels, shape);
            let mut period = 0;
            client.GetDevicePeriod(Some(&mut period), None)?;
            // A little longer than the usual 3 to 10 ms, so a busy PC doesn't crackle.
            let mut period = period.max(200_000);
            let open = |c: &IAudioClient, p: i64| {
                c.Initialize(
                    AUDCLNT_SHAREMODE_EXCLUSIVE,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    p,
                    p,
                    (&raw const f).cast(),
                    None,
                )
            };
            let mut done = open(&client, period);
            if done.as_ref().is_err_and(|e| e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED) {
                // It says which size it wants, and wants to be asked anew.
                period = (10_000_000.0 * client.GetBufferSize()? as f64 / rate as f64).round() as i64;
                client = device.Activate(CLSCTX_ALL, None)?;
                done = open(&client, period);
            }
            if let Err(e) = done {
                match e.code() {
                    AUDCLNT_E_DEVICE_IN_USE => bail!("Another program has the sound device to itself"),
                    AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED => {
                        bail!("Windows is set not to let programs have this sound device to themselves")
                    }
                    _ => return Err(e).context("The sound device refused"),
                }
            }
            let event = Event(CreateEventW(None, false, false, PCWSTR::null())?);
            client.SetEventHandle(event.0)?;
            Ok(Device { frames: client.GetBufferSize()?, render: client.GetService()?, client, event, shape })
        }
    }

    unsafe fn fill(&self, channels: u16, samples: &mut dyn FnMut() -> f32) -> windows::core::Result<()> {
        unsafe {
            let to = self.render.GetBuffer(self.frames)?;
            let bytes = std::slice::from_raw_parts_mut(to, self.frames as usize * channels as usize * self.shape.bytes);
            for out in bytes.chunks_exact_mut(self.shape.bytes) {
                pack(samples(), self.shape, out);
            }
            self.render.ReleaseBuffer(self.frames, 0)
        }
    }
}

impl Exclusive {
    /// Takes the sound device over. `lost` is set if it goes away later.
    pub fn open(rate: u32, channels: u16, volume: f32, paused: bool, lost: Arc<AtomicBool>) -> Result<Exclusive> {
        let knobs = Arc::new(Knobs { paused: paused.into(), volume: volume.to_bits().into(), ..Default::default() });
        let (say, opened) = channel();
        let (start, song) = channel::<Samples>();
        let k = knobs.clone();
        // Mono goes to both sides.
        let out = channels.max(2);
        let thread = std::thread::Builder::new().name("exclusive".into()).spawn(move || {
            // SAFETY: COM is started before the device is opened and stopped after it's dropped;
            // each buffer is filled within the size asked for.
            unsafe {
                if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                    return;
                }
                match Device::open(rate, out) {
                    Err(e) => _ = say.send(Err(e)),
                    Ok(d) => {
                        _ = say.send(Ok(d.shape));
                        if let Ok(samples) = song.recv() {
                            _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
                            if hold(d, rate, out, channels == 1, samples, &k).is_err() {
                                lost.store(true, Relaxed);
                            }
                        }
                    }
                }
                CoUninitialize();
            }
        })?;
        let mut it = Exclusive { knobs, thread: Some(thread), start: Some(start), shape: SHAPES[0] };
        it.shape = opened.recv_timeout(Duration::from_secs(3)).context("The sound device didn't answer")??;
        Ok(it)
    }

    pub fn play(&mut self, samples: Samples) {
        if let Some(s) = self.start.take() {
            _ = s.send(samples);
        }
    }

    pub fn set_paused(&self, on: bool) {
        self.knobs.paused.store(on, Relaxed);
    }

    pub fn set_volume(&self, v: f32) {
        self.knobs.volume.store(v.to_bits(), Relaxed);
    }
}

/// Plays the song to its end or a stop. Through a longer pause others may have the device.
unsafe fn hold(mut d: Device, rate: u32, channels: u16, mono: bool, mut song: Samples, k: &Knobs) -> Result<()> {
    unsafe {
        loop {
            let done = run(&d, channels, mono, &mut song, k);
            _ = d.client.Stop();
            drop(d);
            done?;
            while k.paused.load(Relaxed) && !k.stop.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(30));
            }
            if k.stop.load(Relaxed) {
                return Ok(());
            }
            d = Device::open(rate, channels)?;
        }
    }
}

/// Until it's stopped, or has been paused for a while.
unsafe fn run(d: &Device, channels: u16, mono: bool, song: &mut Samples, k: &Knobs) -> windows::core::Result<()> {
    unsafe {
        let (mut started, mut since) = (false, None);
        while !k.stop.load(Relaxed) {
            let (paused, volume) = (k.paused.load(Relaxed), f32::from_bits(k.volume.load(Relaxed)));
            if !paused {
                since = None;
            } else if since.get_or_insert_with(Instant::now).elapsed() > LET_GO {
                return Ok(());
            }
            let mut kept = None;
            let mut next = || {
                if paused {
                    return 0.0;
                }
                let s = kept.take().unwrap_or_else(|| {
                    let s = song.next().unwrap_or(0.0);
                    if mono {
                        kept = Some(s)
                    }
                    s
                });
                // At full volume nothing is touched.
                if volume == 1.0 { s } else { s * volume }
            };
            d.fill(channels, &mut next)?;
            if !std::mem::replace(&mut started, true) {
                d.client.Start()?;
            }
            // A device that was pulled out never signals again; the next fill then says so.
            WaitForSingleObject(d.event.0, 500);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_numbers_come_back_exactly() {
        let mut b = [0u8; 4];
        for v in [i16::MIN, -32767, -1, 0, 1, 12345, i16::MAX] {
            let s = v as f32 / 32768.0;
            pack(s, SHAPES[3], &mut b[..2]);
            assert_eq!(i16::from_le_bytes([b[0], b[1]]), v);
            pack(s, SHAPES[2], &mut b[..3]);
            assert_eq!(i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8, (v as i32) << 8);
            pack(s, SHAPES[1], &mut b);
            assert_eq!(i32::from_le_bytes(b), (v as i32) << 16);
            pack(s, SHAPES[0], &mut b);
            assert_eq!(i32::from_le_bytes(b), (v as i32) << 16);
        }
        for v in [-8_388_608i32, -8_388_607, -1, 1, 5_592_405, 8_388_607] {
            for shape in [SHAPES[0], SHAPES[1]] {
                pack(v as f32 / 8_388_608.0, shape, &mut b);
                assert_eq!(i32::from_le_bytes(b), v << 8, "{shape:?}");
            }
        }
        pack(2.0, SHAPES[3], &mut b[..2]);
        assert_eq!(i16::from_le_bytes([b[0], b[1]]), i16::MAX);
    }
}
