// DELTON FORK DELTA: tinfo-1
//! What a host says about the plugin's track reaches the plugin's sink, with no editor, for CLAP
//! and for VST3. The test is the host.

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_void};
use std::num::NonZeroU32;
use std::ptr;
use std::sync::Arc;

use clap_sys::ext::track_info::*;
use nice_plug::prelude::*;

thread_local! {
    static SEEN: RefCell<Vec<TrackInfo>> = const { RefCell::new(Vec::new()) };
    /// What the CLAP host answers `get` with; `None` answers false.
    static TRACK: Cell<Option<clap_track_info>> = const { Cell::new(None) };
    /// Run by the sink, once: a block processed while the track is being told.
    static DURING_SINK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

#[derive(Params)]
struct NoParams {}

struct Probe {
    params: Arc<NoParams>,
}

impl Default for Probe {
    fn default() -> Self {
        Self {
            params: Arc::new(NoParams {}),
        }
    }
}

impl Plugin for Probe {
    const NAME: &'static str = "Track Probe";
    const VENDOR: &'static str = "Nice";
    const URL: &'static str = "https://example.com";
    const EMAIL: &'static str = "info@example.com";
    const VERSION: &'static str = "1.0.0";
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: NonZeroU32::new(1),
        main_output_channels: NonZeroU32::new(1),
        ..AudioIOLayout::const_default()
    }];
    type Editor = ();
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn track_info_sink(&mut self) -> Option<TrackInfoSink> {
        Some(Arc::new(|info| {
            SEEN.with_borrow_mut(|seen| seen.push(info));
            if let Some(run) = DURING_SINK.take() {
                run();
            }
        }))
    }

    fn process(
        &mut self,
        _buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        _context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        ProcessStatus::Normal
    }
}

impl ClapPlugin for Probe {
    const CLAP_ID: &'static str = "com.example.track-probe";
    const CLAP_DESCRIPTION: Option<&'static str> = None;
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect];
}

impl Vst3Plugin for Probe {
    const VST3_CLASS_ID: [u8; 16] = *b"TrackInfoProbe!!";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx];
}

// In a module of their own: the macros import names the test uses
mod exports {
    use super::Probe;
    use std::ffi::c_void;

    nice_plug::nice_export_clap!(@unexported Probe);
    nice_plug::nice_export_vst3!(@unexported Probe);

    pub fn clap_factory() -> *const c_void {
        assert!(self::clap::init(c"probe".as_ptr()));
        self::clap::get_factory(clap_sys::factory::plugin_factory::CLAP_PLUGIN_FACTORY_ID.as_ptr())
    }

    pub fn vst3_factory() -> *mut c_void {
        self::vst3_entry::GetPluginFactory().cast()
    }
}

fn seen() -> Vec<TrackInfo> {
    SEEN.with_borrow_mut(std::mem::take)
}

fn track(flags: u64, name: &str, rgba: [u8; 4], channels: i32) -> clap_track_info {
    let mut info: clap_track_info = unsafe { std::mem::zeroed() };
    info.flags = flags;
    for (to, from) in info.name.iter_mut().zip(name.bytes()) {
        *to = from as c_char;
    }
    info.color = clap_sys::color::clap_color {
        red: rgba[0],
        green: rgba[1],
        blue: rgba[2],
        alpha: rgba[3],
    };
    info.audio_channel_count = channels;
    info
}

unsafe extern "C" fn host_get(
    _: *const clap_sys::host::clap_host,
    info: *mut clap_track_info,
) -> bool {
    match TRACK.get() {
        Some(track) => {
            unsafe { info.write(track) };
            true
        }
        None => false,
    }
}

static HOST_TRACK_INFO: clap_host_track_info = clap_host_track_info {
    get: Some(host_get),
};

unsafe extern "C" fn get_extension(
    _: *const clap_sys::host::clap_host,
    id: *const c_char,
) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == CLAP_EXT_TRACK_INFO {
        (&raw const HOST_TRACK_INFO).cast()
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn request(_: *const clap_sys::host::clap_host) {}

#[test]
fn clap_tells_the_track_at_init_and_on_each_change() {
    use clap_sys::factory::plugin_factory::clap_plugin_factory;

    let host = clap_sys::host::clap_host {
        clap_version: clap_sys::version::CLAP_VERSION,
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
    const NAME: u64 = CLAP_TRACK_INFO_HAS_TRACK_NAME;
    const COLOR: u64 = CLAP_TRACK_INFO_HAS_TRACK_COLOR;
    let red = [200, 10, 20, 255];
    TRACK.set(Some(track(NAME | COLOR, "Drums", red, 0)));

    let factory = exports::clap_factory().cast::<clap_plugin_factory>();
    let plugin = unsafe {
        ((*factory).create_plugin.unwrap())(factory, &host, c"com.example.track-probe".as_ptr())
    };
    let p = unsafe { &*plugin };
    assert!(unsafe { p.init.unwrap()(plugin) });
    let extension = unsafe { p.get_extension.unwrap()(plugin, CLAP_EXT_TRACK_INFO.as_ptr()) }
        .cast::<clap_plugin_track_info>();
    let changed = move |to: Option<clap_track_info>| {
        TRACK.set(to);
        unsafe { (*extension).changed.unwrap()(plugin) };
    };

    let ordinary = Some(TrackFlags::default());
    let color = Some(TrackColor::new(200, 10, 20, 255));
    let drums = TrackInfo::new("Drums", color).with_flags(ordinary);
    assert_eq!(seen(), [drums], "at init");

    changed(Some(track(NAME | COLOR, "Drums", red, 0)));
    assert_eq!(seen(), [], "the same again");

    changed(Some(track(NAME, "Drums", red, 0)));
    assert_eq!(
        seen(),
        [TrackInfo::new("Drums", None).with_flags(ordinary)],
        "the colour is taken away"
    );

    changed(Some(track(COLOR, "Drums", red, 0)));
    assert_eq!(
        seen(),
        [TrackInfo::new("", color).with_flags(ordinary)],
        "the name is taken away"
    );

    let kinds = CLAP_TRACK_INFO_HAS_AUDIO_CHANNEL | CLAP_TRACK_INFO_IS_FOR_BUS;
    changed(Some(track(NAME | kinds, "Sum", red, 6)));
    let bus = Some(TrackFlags {
        bus: true,
        ..TrackFlags::default()
    });
    assert_eq!(
        seen(),
        [TrackInfo::new("Sum", None)
            .with_flags(bus)
            .with_audio_channels(Some(6))]
    );
    changed(Some(track(
        CLAP_TRACK_INFO_IS_FOR_RETURN_TRACK | CLAP_TRACK_INFO_IS_FOR_MASTER,
        "",
        red,
        6,
    )));
    let both = Some(TrackFlags {
        return_track: true,
        master: true,
        bus: false,
    });
    assert_eq!(seen(), [TrackInfo::default().with_flags(both)]);
    // A proxy host's mark for a kind it was not told.
    changed(Some(track(NAME | (1 << 63), "Sum", red, 0)));
    assert_eq!(seen(), [TrackInfo::new("Sum", None)]);

    changed(None);
    assert_eq!(seen(), [], "a get that fails changes nothing");

    // A block processed from inside the sink: the plugin is not locked to tell it.
    unsafe {
        assert!(p.activate.unwrap()(plugin, 48_000.0, 1, 16));
        assert!(p.start_processing.unwrap()(plugin));
    }
    let status = std::rc::Rc::new(Cell::new(None));
    let out = status.clone();
    DURING_SINK.set(Some(Box::new(move || out.set(Some(process_one(plugin))))));
    changed(Some(track(NAME, "Late", red, 0)));
    assert_eq!(
        status.get(),
        Some(clap_sys::process::CLAP_PROCESS_CONTINUE_IF_NOT_QUIET)
    );
    unsafe {
        p.stop_processing.unwrap()(plugin);
        p.deactivate.unwrap()(plugin);
        p.destroy.unwrap()(plugin);
    }
}

fn process_one(plugin: *const clap_sys::plugin::clap_plugin) -> i32 {
    use clap_sys::audio_buffer::clap_audio_buffer;
    use clap_sys::events::{clap_event_header, clap_input_events, clap_output_events};

    unsafe extern "C" fn size(_: *const clap_input_events) -> u32 {
        0
    }
    unsafe extern "C" fn get(_: *const clap_input_events, _: u32) -> *const clap_event_header {
        ptr::null()
    }
    unsafe extern "C" fn push(_: *const clap_output_events, _: *const clap_event_header) -> bool {
        true
    }
    let mut samples = [[0.0f32; 16]; 2];
    let mut channels = samples.each_mut().map(|channel| channel.as_mut_ptr());
    let buffer = |data: *mut *mut f32| clap_audio_buffer {
        data32: data.cast(),
        data64: ptr::null_mut(),
        channel_count: 1,
        latency: 0,
        constant_mask: 0,
    };
    let input = buffer(&mut channels[0]);
    let mut output = buffer(&mut channels[1]);
    let in_events = clap_input_events {
        ctx: ptr::null_mut(),
        size: Some(size),
        get: Some(get),
    };
    let out_events = clap_output_events {
        ctx: ptr::null_mut(),
        try_push: Some(push),
    };
    let process = clap_sys::process::clap_process {
        steady_time: -1,
        frames_count: 16,
        transport: ptr::null(),
        audio_inputs: &input,
        audio_outputs: &mut output,
        audio_inputs_count: 1,
        audio_outputs_count: 1,
        in_events: &in_events,
        out_events: &out_events,
    };
    unsafe { (*plugin).process.unwrap()(plugin, &process) }
}

mod vst3_host {
    use super::*;
    use vst3::Steinberg::Vst::*;
    use vst3::Steinberg::*;
    use vst3::{Class, ComPtr, ComWrapper, Interface};

    /// One `setChannelContextInfos` list: only the keys that are given.
    #[derive(Default)]
    struct List {
        name: Option<&'static str>,
        ints: Vec<(&'static CStr, i64)>,
    }

    impl Class for List {
        type Interfaces = (IAttributeList,);
    }

    impl IAttributeListTrait for List {
        unsafe fn setInt(&self, _: *const c_char, _: int64) -> tresult {
            kNotImplemented
        }
        unsafe fn getInt(&self, id: *const c_char, value: *mut int64) -> tresult {
            let id = unsafe { CStr::from_ptr(id) };
            match self.ints.iter().find(|(key, _)| *key == id) {
                Some((_, found)) => {
                    unsafe { *value = *found };
                    kResultOk
                }
                None => kResultFalse,
            }
        }
        unsafe fn setFloat(&self, _: *const c_char, _: f64) -> tresult {
            kNotImplemented
        }
        unsafe fn getFloat(&self, _: *const c_char, _: *mut f64) -> tresult {
            kResultFalse
        }
        unsafe fn setString(&self, _: *const c_char, _: *const TChar) -> tresult {
            kNotImplemented
        }
        unsafe fn getString(&self, id: *const c_char, out: *mut TChar, size: uint32) -> tresult {
            let id = unsafe { CStr::from_ptr(id) };
            let Some(name) = self.name.filter(|_| id.to_bytes() == b"channel name") else {
                return kResultFalse;
            };
            let room = size as usize / size_of::<TChar>();
            let units = name.encode_utf16().chain([0]).take(room);
            for (i, unit) in units.enumerate() {
                unsafe { *out.add(i) = unit as TChar };
            }
            kResultOk
        }
        unsafe fn setBinary(&self, _: *const c_char, _: *const c_void, _: uint32) -> tresult {
            kNotImplemented
        }
        unsafe fn getBinary(
            &self,
            _: *const c_char,
            _: *mut *const c_void,
            _: *mut uint32,
        ) -> tresult {
            kResultFalse
        }
    }

    #[test]
    fn vst3_collects_the_lists_and_tells_the_whole() {
        let factory =
            unsafe { ComPtr::<IPluginFactory>::from_raw(super::exports::vst3_factory().cast()) }
                .unwrap();
        let mut class: PClassInfo = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { factory.getClassInfo(0, &mut class) }, kResultOk);
        let mut object: *mut c_void = ptr::null_mut();
        let created = unsafe {
            factory.createInstance(
                class.cid.as_ptr(),
                vst3::Steinberg::Vst::IComponent::IID.as_ptr().cast(),
                &mut object,
            )
        };
        assert_eq!(created, kResultOk);
        let component = unsafe { ComPtr::<IComponent>::from_raw(object.cast()) }.unwrap();
        assert_eq!(unsafe { component.initialize(ptr::null_mut()) }, kResultOk);
        let listener = component.cast::<ChannelContext::IInfoListener>().unwrap();
        let tell = |list: List| {
            let list = ComWrapper::new(list)
                .to_com_ptr::<IAttributeList>()
                .unwrap();
            let result = unsafe {
                use ChannelContext::IInfoListenerTrait;
                listener.setChannelContextInfos(list.as_ptr())
            };
            assert_eq!(result, kResultOk);
        };

        let named = |name| List {
            name: Some(name),
            ..List::default()
        };
        tell(named("Vocals"));
        assert_eq!(seen(), [TrackInfo::new("Vocals", None)]);

        // The colour in a list of its own keeps the name. ARGB.
        let color = List {
            ints: vec![(c"channel color", 0x80_10_20_30)],
            ..List::default()
        };
        tell(color);
        let rgba = Some(TrackColor::new(0x10, 0x20, 0x30, 0x80));
        assert_eq!(seen(), [TrackInfo::new("Vocals", rgba)]);
        tell(named("Vocals"));
        assert_eq!(seen(), [], "the same again");

        tell(List {
            ints: vec![(c"channel index", 4), (c"channel plugin location", 1)],
            ..List::default()
        });
        assert_eq!(
            seen(),
            [TrackInfo::new("Vocals", rgba)
                .with_channel_index(Some(4))
                .with_location(Some(PluginLocation::PostFader))]
        );
        tell(named(""));
        assert_eq!(seen()[0].track_name(), None, "an empty name is none");

        assert_eq!(unsafe { component.terminate() }, kResultOk);
    }
}
