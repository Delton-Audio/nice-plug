// DELTON FORK DELTA: dfix-fork-1
//! `ProcessContext::execute_gui` never runs the task inside `process`, not even when the host calls
//! `process` on its main thread (an offline render). The test is the host: every call, `process`
//! included, comes from the thread that created the plugin, which is its main thread.

use std::cell::Cell;
use std::ffi::{c_char, c_void};
use std::num::NonZeroU32;
use std::ptr;
use std::sync::Arc;

use nice_plug::prelude::*;

thread_local! {
    /// Set by `process` while it runs.
    static IN_PROCESS: Cell<bool> = const { Cell::new(false) };
    /// Times the task ran.
    static RUNS: Cell<usize> = const { Cell::new(0) };
    /// Times the task ran while `process` was on the stack.
    static INSIDE: Cell<usize> = const { Cell::new(0) };
}

#[derive(Default, Params)]
struct NoParams {}

#[derive(Default)]
struct Probe {
    params: Arc<NoParams>,
}

impl Plugin for Probe {
    const NAME: &'static str = "Execute Gui Probe";
    const VENDOR: &'static str = "Nice";
    const URL: &'static str = "https://example.com";
    const EMAIL: &'static str = "info@example.com";
    const VERSION: &'static str = "1.0.0";

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: NonZeroU32::new(2),
        main_output_channels: NonZeroU32::new(2),
        ..AudioIOLayout::const_default()
    }];

    type Editor = ();
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn task_executor(&mut self) -> TaskExecutor<Self> {
        Box::new(|()| {
            RUNS.set(RUNS.get() + 1);
            if IN_PROCESS.get() {
                INSIDE.set(INSIDE.get() + 1);
            }
        })
    }

    fn process(
        &mut self,
        _buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        IN_PROCESS.set(true);
        context.execute_gui(());
        IN_PROCESS.set(false);
        ProcessStatus::Normal
    }
}

impl ClapPlugin for Probe {
    const CLAP_ID: &'static str = "com.example.execute-gui-probe";
    const CLAP_DESCRIPTION: Option<&'static str> = None;
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect];
}

impl Vst3Plugin for Probe {
    const VST3_CLASS_ID: [u8; 16] = *b"ExecuteGuiProbe!";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx];
}

nice_plug::nice_export_clap!(@unexported Probe);
nice_plug::nice_export_vst3!(@unexported Probe);

const FRAMES: usize = 64;

/// The buffers of one stereo block.
struct Block {
    samples: Vec<Vec<f32>>,
    pointers: Vec<*mut f32>,
}

impl Block {
    fn new() -> Self {
        let mut samples = vec![vec![0.0f32; FRAMES]; 2];
        let pointers = samples.iter_mut().map(|c| c.as_mut_ptr()).collect();
        Self { samples, pointers }
    }
}

#[test]
fn clap_process_on_the_main_thread_never_runs_the_task_inside() {
    use clap_sys::audio_buffer::clap_audio_buffer;
    use clap_sys::events::{clap_event_header, clap_input_events, clap_output_events};
    use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
    use clap_sys::host::clap_host;
    use clap_sys::process::clap_process;
    use clap_sys::version::CLAP_VERSION;

    unsafe extern "C" fn get_extension(_: *const clap_host, _: *const c_char) -> *const c_void {
        ptr::null()
    }
    unsafe extern "C" fn request(_: *const clap_host) {}
    unsafe extern "C" fn size(_: *const clap_input_events) -> u32 {
        0
    }
    unsafe extern "C" fn get(_: *const clap_input_events, _: u32) -> *const clap_event_header {
        ptr::null()
    }
    unsafe extern "C" fn try_push(
        _: *const clap_output_events,
        _: *const clap_event_header,
    ) -> bool {
        true
    }

    let host = clap_host {
        clap_version: CLAP_VERSION,
        host_data: ptr::null_mut(),
        name: c"test".as_ptr(),
        vendor: c"test".as_ptr(),
        url: c"test".as_ptr(),
        version: c"1".as_ptr(),
        get_extension: Some(get_extension),
        request_restart: Some(request),
        request_process: Some(request),
        request_callback: Some(request),
    };

    assert!(self::clap::init(c"probe".as_ptr()));
    let factory = self::clap::get_factory(CLAP_PLUGIN_FACTORY_ID.as_ptr())
        .cast::<clap_plugin_factory>();
    let plugin = unsafe {
        ((*factory).create_plugin.unwrap())(
            factory,
            &host,
            c"com.example.execute-gui-probe".as_ptr(),
        )
    };
    assert!(!plugin.is_null());
    let p = unsafe { &*plugin };
    let mut block = Block::new();
    let mut input = Block::new();
    unsafe {
        assert!(p.init.unwrap()(plugin));
        assert!(p.activate.unwrap()(plugin, 48_000.0, 1, FRAMES as u32));
        assert!(p.start_processing.unwrap()(plugin));
        // Whatever activation queued.
        p.on_main_thread.unwrap()(plugin);
        RUNS.set(0);
        INSIDE.set(0);

        let input_buffer = clap_audio_buffer {
            data32: input.pointers.as_mut_ptr().cast(),
            data64: ptr::null_mut(),
            channel_count: 2,
            latency: 0,
            constant_mask: 0,
        };
        let mut output_buffer = clap_audio_buffer {
            data32: block.pointers.as_mut_ptr().cast(),
            data64: ptr::null_mut(),
            channel_count: 2,
            latency: 0,
            constant_mask: 0,
        };
        let in_events = clap_input_events {
            ctx: ptr::null_mut(),
            size: Some(size),
            get: Some(get),
        };
        let out_events = clap_output_events {
            ctx: ptr::null_mut(),
            try_push: Some(try_push),
        };
        let process = clap_process {
            steady_time: -1,
            frames_count: FRAMES as u32,
            transport: ptr::null(),
            audio_inputs: &input_buffer,
            audio_outputs: &mut output_buffer,
            audio_inputs_count: 1,
            audio_outputs_count: 1,
            in_events: &in_events,
            out_events: &out_events,
        };
        p.process.unwrap()(plugin, &process);
    }
    assert_eq!(INSIDE.get(), 0, "the task ran inside `process`");
    assert_eq!(RUNS.get(), 0, "the task ran before the host's next turn");

    unsafe {
        p.on_main_thread.unwrap()(plugin);
    }
    assert_eq!((RUNS.get(), INSIDE.get()), (1, 0));

    unsafe {
        p.stop_processing.unwrap()(plugin);
        p.deactivate.unwrap()(plugin);
        p.destroy.unwrap()(plugin);
    }
    self::clap::deinit();
    assert_eq!(block.samples.len(), 2);
}

/// The VST3 main thread of the wrapper is served by the Windows message loop here.
#[cfg(target_os = "windows")]
#[test]
fn vst3_process_on_the_main_thread_never_runs_the_task_inside() {
    use ::vst3::Steinberg::Vst::{
        AudioBusBuffers, AudioBusBuffers__type0, IAudioProcessor, IAudioProcessorTrait, IComponent,
        IComponentTrait, ProcessData, ProcessSetup,
    };
    use ::vst3::Steinberg::{
        IPluginBaseTrait, IPluginFactory, IPluginFactoryTrait, PClassInfo, kResultOk,
    };
    use ::vst3::{ComPtr, Interface};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
    };

    fn pump() {
        let mut message = MSG::default();
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
    }

    let factory = unsafe {
        ComPtr::<IPluginFactory>::from_raw(self::vst3_entry::GetPluginFactory().cast())
    }
    .unwrap();
    let mut info: PClassInfo = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { factory.getClassInfo(0, &mut info) }, kResultOk);
    let mut object: *mut c_void = ptr::null_mut();
    assert_eq!(
        unsafe {
            factory.createInstance(
                info.cid.as_ptr(),
                IComponent::IID.as_ptr().cast(),
                &mut object,
            )
        },
        kResultOk
    );
    let component = unsafe { ComPtr::<IComponent>::from_raw(object.cast()) }.unwrap();
    assert_eq!(unsafe { component.initialize(ptr::null_mut()) }, kResultOk);
    let processor = component.cast::<IAudioProcessor>().unwrap();

    let mut setup = ProcessSetup {
        processMode: 0,
        symbolicSampleSize: 0,
        maxSamplesPerBlock: FRAMES as i32,
        sampleRate: 48_000.0,
    };
    let mut block = Block::new();
    let mut input = Block::new();
    unsafe {
        assert_eq!(processor.setupProcessing(&mut setup), kResultOk);
        assert_eq!(component.setActive(1), kResultOk);
        processor.setProcessing(1);
    }
    pump();
    RUNS.set(0);
    INSIDE.set(0);

    let mut inputs = AudioBusBuffers {
        numChannels: 2,
        silenceFlags: 0,
        __field0: AudioBusBuffers__type0 {
            channelBuffers32: input.pointers.as_mut_ptr(),
        },
    };
    let mut outputs = AudioBusBuffers {
        numChannels: 2,
        silenceFlags: 0,
        __field0: AudioBusBuffers__type0 {
            channelBuffers32: block.pointers.as_mut_ptr(),
        },
    };
    let mut data: ProcessData = unsafe { std::mem::zeroed() };
    data.numSamples = FRAMES as i32;
    data.numInputs = 1;
    data.numOutputs = 1;
    data.inputs = &mut inputs;
    data.outputs = &mut outputs;
    assert_eq!(unsafe { processor.process(&mut data) }, kResultOk);
    assert_eq!(INSIDE.get(), 0, "the task ran inside `process`");
    assert_eq!(RUNS.get(), 0, "the task ran before the host's next turn");

    pump();
    assert_eq!((RUNS.get(), INSIDE.get()), (1, 0));

    unsafe {
        processor.setProcessing(0);
        component.setActive(0);
        component.terminate();
    }
    assert_eq!(block.samples.len(), 2);
}
