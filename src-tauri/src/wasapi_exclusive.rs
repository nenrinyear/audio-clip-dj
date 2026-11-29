//! Native event-driven exclusive output, owned by a single Windows worker thread.
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::Audio::*,
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
            },
            Threading::{CreateEventW, WaitForSingleObject},
        },
    },
    core::{HSTRING, PCWSTR, Result},
};

struct ComApartment;
impl Drop for ComApartment {
    fn drop(&mut self) {
        // Created and dropped on the stream worker thread.
        unsafe { CoUninitialize() }
    }
}

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(crate) struct ExclusiveOutput {
    renderer: IAudioRenderClient,
    client: IAudioClient,
    event: Event,
    _apartment: ComApartment,
    frames: u32,
    scratch: Vec<i16>,
    pub(crate) rate: u32,
}

impl ExclusiveOutput {
    pub(crate) fn open(endpoint_id: &str, rate: u32) -> Result<Self> {
        // All COM interfaces and the event are owned by this thread. The format
        // remains valid for Initialize, which copies it.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let apartment = ComApartment;
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let id = HSTRING::from(endpoint_id);
            let endpoint = enumerator.GetDevice(&id)?;
            let format = WAVEFORMATEX {
                wFormatTag: 1,
                nChannels: 2,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut client: IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;
            let mut period = 0;
            client.GetDevicePeriod(None, Some(&mut period))?;
            let initialize = |client: &IAudioClient, period| {
                client.Initialize(
                    AUDCLNT_SHAREMODE_EXCLUSIVE,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    period,
                    period,
                    &format,
                    None,
                )
            };
            match initialize(&client, period) {
                Err(error) if error.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
                    let aligned = i64::from(client.GetBufferSize()?);
                    let period = (aligned * 10_000_000 + i64::from(rate) / 2) / i64::from(rate);
                    drop(client);
                    client = endpoint.Activate(CLSCTX_ALL, None)?;
                    initialize(&client, period)?;
                }
                result => result?,
            }
            let event = Event(CreateEventW(None, false, false, PCWSTR::null())?);
            client.SetEventHandle(event.0)?;
            let frames = client.GetBufferSize()?;
            let renderer: IAudioRenderClient = client.GetService()?;
            renderer.GetBuffer(frames)?;
            renderer.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            client.Start()?;
            Ok(Self {
                renderer,
                client,
                event,
                _apartment: apartment,
                frames,
                scratch: vec![0; frames as usize * 2],
                rate,
            })
        }
    }

    pub(crate) fn render_next(&mut self, render: &mut impl FnMut(&mut [i16])) -> Result<bool> {
        // WASAPI grants exclusive access to exactly one full interleaved PCM buffer
        // until ReleaseBuffer. Neither the slice nor its pointer escapes this call.
        unsafe {
            match WaitForSingleObject(self.event.0, 100) {
                WAIT_OBJECT_0 => {
                    let buffer = self.renderer.GetBuffer(self.frames)?;
                    render(&mut self.scratch);
                    std::ptr::copy_nonoverlapping(
                        self.scratch.as_ptr().cast::<u8>(),
                        buffer,
                        self.scratch.len() * size_of::<i16>(),
                    );
                    self.renderer.ReleaseBuffer(self.frames, 0)?;
                    Ok(true)
                }
                WAIT_TIMEOUT => Ok(false),
                _ => Err(windows::core::Error::from_thread()),
            }
        }
    }
}

impl Drop for ExclusiveOutput {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}
