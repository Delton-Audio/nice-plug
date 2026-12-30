use atomic_refcell::AtomicRefMut;
use nice_plug_core::audio_setup::AuxiliaryBuffers;
// DELTON FORK DELTA
use nice_plug_core::context::process::{ParamAutomationPoint, Transport};
use nice_plug_core::midi::{Channel, Key, MidiConfig, NoteEvent, VoiceID};
use nice_plug_core::params::ParamFlags;
use nice_plug_core::plugin::ProcessStatus;
use std::ffi::c_void;
use std::mem::{self, MaybeUninit};
use std::num::NonZeroU32;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use vst3::Steinberg::Vst::ProcessContext_::StatesAndFlags_::{
    kBarPositionValid, kCycleActive, kCycleValid, kPlaying, kProjectTimeMusicValid, kRecording,
    kTempoValid, kTimeSigValid,
};
use vst3::Steinberg::Vst::{
    BusDirection, CString,
    ChannelContext::{IInfoListener, IInfoListenerTrait},
    CtrlNumber,
    Event_::EventTypes_,
    IAttributeList, IAudioProcessor, IAudioProcessorTrait, IComponent, IComponentHandler,
    IComponentTrait, IEditController, IEditControllerTrait, IEventListTrait, IMidiMapping,
    IMidiMappingTrait, INoteExpressionController, INoteExpressionControllerTrait,
    IParamValueQueueTrait, IParameterChangesTrait, IProcessContextRequirements,
    IProcessContextRequirements_, IProcessContextRequirementsTrait, IUnitInfo, IUnitInfoTrait,
    IoMode, MediaType, NoteExpressionTypeID, NoteExpressionTypeInfo, NoteExpressionValue,
    NoteExpressionValueDescription, ParamID, ParamValue, ParameterInfo,
    ParameterInfo_::ParameterFlags_,
    ProcessData, ProcessSetup, ProgramListID, ProgramListInfo, SpeakerArrangement, String128,
    TChar, UnitID, UnitInfo, kNoParamId, kNoParentUnitId, kNoProgramListId, kRootUnitId,
};
use vst3::Steinberg::{
    FIDString, FUnknown, IBStream, IBStreamTrait, IPlugView, IPluginBaseTrait, TBool, TUID, int16,
    int32, kInvalidArgument, kNoInterface, kResultFalse, kResultOk, tresult, uint32,
};
use vst3::{Class, ComRef};
use widestring::U16CStr;

use super::inner::{ProcessEvent, WrapperInner};
use super::note_expressions;
use super::setup::{buffer_config_for_setup, layout_matches};
use super::util::{VST3_MIDI_CCS, VST3_MIDI_NUM_PARAMS, VST3_MIDI_PARAMS_START, u16strlcpy};
// DELTON FORK DELTA: fpass-host
use super::util::host_name_from_context;
use super::util::{VST3_MIDI_CHANNELS, VST3_MIDI_PARAMS_END};
// DELTON FORK DELTA: fpass-host
use nice_plug_core::host_info::HostInfo;
// DELTON FORK DELTA: hpre-3
use super::inner::MidiPresetChange;
use super::util::{
    PROGRAM_LIST_ID, VST3_CTRL_PROGRAM_CHANGE, VST3_MIDI_PRESET_NUM_PARAMS, VST3_PROGRAM_PARAM_ID,
    midi_preset_param, midi_preset_param_id, program_from_normalized, program_to_normalized,
};
use crate::util::permit_alloc;
use crate::wrapper::state;
use crate::wrapper::util::buffer_management::{BufferManager, ChannelPointers};
use crate::wrapper::util::{clamp_input_event_timing, process_wrapper, whole_bars_since};
use crate::wrapper::vst3::Vst3Plugin;

#[allow(clippy::unnecessary_cast)]
const K_SYMBOLIC_SAMPLE_SIZE_32: i32 = vst3::Steinberg::Vst::SymbolicSampleSizes_::kSample32 as i32;
#[allow(clippy::unnecessary_cast)]
const K_MEDIA_TYPE_AUDIO: i32 = vst3::Steinberg::Vst::MediaTypes_::kAudio as i32;
#[allow(clippy::unnecessary_cast)]
const K_MEDIA_TYPE_EVENT: i32 = vst3::Steinberg::Vst::MediaTypes_::kEvent as i32;
#[allow(clippy::unnecessary_cast)]
const K_BUS_DIRECTION_INPUT: i32 = vst3::Steinberg::Vst::BusDirections_::kInput as i32;
#[allow(clippy::unnecessary_cast)]
const K_BUS_DIRECTION_OUTPUT: i32 = vst3::Steinberg::Vst::BusDirections_::kOutput as i32;
#[allow(clippy::unnecessary_cast)]
const K_BUS_TYPE_MAIN: i32 = vst3::Steinberg::Vst::BusTypes_::kMain as i32;
#[allow(clippy::unnecessary_cast)]
const K_BUS_TYPE_AUX: i32 = vst3::Steinberg::Vst::BusTypes_::kAux as i32;

pub struct Wrapper<P: Vst3Plugin> {
    inner: Arc<WrapperInner<P>>,
}

/// Zeroes every output channel the host passed for a block the plugin will not process (a
/// faulted instance, or a panic in `process`). Null pointers are skipped and `numSamples` bounds
/// every write. If even the zeroing panics, it returns without writing more.
// DELTON FORK DELTA: hqk-2
fn silence_outputs_guarded(data: *mut ProcessData) {
    if data.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let data = unsafe { &*data };
        if data.numSamples > 0 && !data.outputs.is_null() && data.numOutputs > 0 {
            for bus_idx in 0..data.numOutputs as usize {
                let bus = unsafe { &*data.outputs.add(bus_idx) };
                let channels = unsafe { bus.__field0.channelBuffers32 };
                if channels.is_null() {
                    continue;
                }
                for channel_idx in 0..bus.numChannels.max(0) as usize {
                    let samples = unsafe { *channels.add(channel_idx) };
                    if !samples.is_null() {
                        unsafe {
                            std::slice::from_raw_parts_mut(samples, data.numSamples as usize)
                        }
                        .fill(0.0);
                    }
                }
            }
        }
    }));
}

impl<P: Vst3Plugin> Class for Wrapper<P> {
    type Interfaces = (
        IComponent,
        IEditController,
        IAudioProcessor,
        IMidiMapping,
        INoteExpressionController,
        IProcessContextRequirements,
        IUnitInfo,
        IInfoListener,
    );
}

impl<P: Vst3Plugin> Wrapper<P> {
    pub fn new() -> Self {
        Self {
            inner: WrapperInner::new(),
        }
    }
}

impl<P: Vst3Plugin> Default for Wrapper<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: Vst3Plugin> Drop for Wrapper<P> {
    fn drop(&mut self) {
        // DELTON FORK DELTA: npgate-1: before `inner` goes, so no off-thread path is left holding an
        // upgraded reference that would drop it on its own thread
        self.inner.lifetime_gate.close();

        crate::nice_debug_assert_eq!(Arc::strong_count(&self.inner), 1);
    }
}

impl<P: Vst3Plugin> IPluginBaseTrait for Wrapper<P> {
    unsafe fn initialize(&self, context: *mut FUnknown) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IPluginBase::initialize", kResultFalse, || {
                // The host's context is how the plugin learns the host's name. A host that gives no
                // context, or one without `IHostApplication`, gets no call. A host that initializes
                // the same instance twice gets two calls.
                // DELTON FORK DELTA: fpass-host
                // Nothing holds the plugin lock this early: the host has not activated it.
                if let Some(name) = unsafe { host_name_from_context(context) }
                    && let Some(mut plugin) = self.inner.plugin.try_lock()
                {
                    plugin.attach_host_info(HostInfo {
                        name: Some(name),
                        vendor: None,
                        version: None,
                    });
                }

                // We don't need or allow any other initialization logic
                kResultOk
            })
    }

    unsafe fn terminate(&self) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IPluginBase::terminate", kResultFalse, || kResultOk)
    }
}

impl<P: Vst3Plugin> IComponentTrait for Wrapper<P> {
    unsafe fn getControllerClassId(&self, _class_id: *mut TUID) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IComponent::getControllerClassId", kResultFalse, || {
                // We won't separate the edit controller to keep the implementation a bit smaller
                kNoInterface
            })
    }

    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard("IComponent::setIoMode", kResultFalse, || {
            // Not quite sure what the point of this is when the processing setup also receives similar
            // information
            kResultOk
        })
    }

    unsafe fn getBusCount(
        &self,
        type_: vst3::Steinberg::Vst::MediaType,
        dir: vst3::Steinberg::Vst::BusDirection,
    ) -> int32 {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard("IComponent::getBusCount", 0, || {
            let current_audio_io_layout = self.inner.current_audio_io_layout.load();

            // A plugin has a main input and output bus if the default number of channels is non-zero,
            // and a plugin can also have auxiliary input and output busses
            match type_ {
                x if x == K_MEDIA_TYPE_AUDIO && dir == K_BUS_DIRECTION_INPUT => {
                    let main_busses = if current_audio_io_layout.main_input_channels.is_some() {
                        1
                    } else {
                        0
                    };
                    let aux_busses = current_audio_io_layout.aux_input_ports.len() as i32;

                    main_busses + aux_busses
                }
                x if x == K_MEDIA_TYPE_AUDIO && dir == K_BUS_DIRECTION_OUTPUT => {
                    let main_busses = if current_audio_io_layout.main_output_channels.is_some() {
                        1
                    } else {
                        0
                    };
                    let aux_busses = current_audio_io_layout.aux_output_ports.len() as i32;

                    main_busses + aux_busses
                }
                x if x == K_MEDIA_TYPE_EVENT
                    && dir == K_BUS_DIRECTION_INPUT
                    && P::MIDI_INPUT >= MidiConfig::Basic =>
                {
                    1
                }
                x if x == K_MEDIA_TYPE_EVENT
                    && dir == K_BUS_DIRECTION_OUTPUT
                    && P::MIDI_OUTPUT >= MidiConfig::Basic =>
                {
                    1
                }
                _ => 0,
            }
        })
    }

    unsafe fn getBusInfo(
        &self,
        type_: vst3::Steinberg::Vst::MediaType,
        dir: vst3::Steinberg::Vst::BusDirection,
        index: int32,
        info: *mut vst3::Steinberg::Vst::BusInfo,
    ) -> tresult {
        check_null_ptr!(info);

        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IComponent::getBusInfo", kResultFalse, || {
                let current_audio_io_layout = self.inner.current_audio_io_layout.load();

                match (type_, dir, index) {
                    (t, d, _) if t == K_MEDIA_TYPE_AUDIO && d == K_BUS_DIRECTION_INPUT => {
                        unsafe { *info = mem::zeroed() };

                        let info = unsafe { &mut *info };
                        info.mediaType = K_MEDIA_TYPE_AUDIO;
                        info.direction = dir;
                        #[allow(clippy::unnecessary_cast)]
                        {
                            info.flags =
                                vst3::Steinberg::Vst::BusInfo_::BusFlags_::kDefaultActive as u32;
                        }

                        let has_main_input = current_audio_io_layout.main_input_channels.is_some();
                        let aux_input_start_idx = if has_main_input { 1 } else { 0 };
                        let aux_input_idx = (index - aux_input_start_idx).max(0) as usize;
                        if index == 0 && has_main_input {
                            info.busType = K_BUS_TYPE_MAIN;
                            info.channelCount =
                                current_audio_io_layout.main_input_channels.unwrap().get() as i32;
                            u16strlcpy(&mut info.name, &current_audio_io_layout.main_input_name());

                            kResultOk
                        } else if aux_input_idx < current_audio_io_layout.aux_input_ports.len() {
                            info.busType = K_BUS_TYPE_AUX;
                            info.channelCount =
                                current_audio_io_layout.aux_input_ports[aux_input_idx].get() as i32;
                            u16strlcpy(
                                &mut info.name,
                                &current_audio_io_layout
                                    .aux_input_name(aux_input_idx)
                                    .expect("Out of bounds auxiliary input port"),
                            );

                            kResultOk
                        } else {
                            kInvalidArgument
                        }
                    }
                    (t, d, _) if t == K_MEDIA_TYPE_AUDIO && d == K_BUS_DIRECTION_OUTPUT => {
                        unsafe { *info = mem::zeroed() };

                        let info = unsafe { &mut *info };
                        info.mediaType = K_MEDIA_TYPE_AUDIO;
                        info.direction = dir;
                        #[allow(clippy::unnecessary_cast)]
                        {
                            info.flags =
                                vst3::Steinberg::Vst::BusInfo_::BusFlags_::kDefaultActive as u32;
                        }

                        let has_main_output =
                            current_audio_io_layout.main_output_channels.is_some();
                        let aux_output_start_idx = if has_main_output { 1 } else { 0 };
                        let aux_output_idx = (index - aux_output_start_idx).max(0) as usize;
                        if index == 0 && has_main_output {
                            info.busType = K_BUS_TYPE_MAIN;
                            // NOTE: See above, this becomes a 0 channel output if the plugin doesn't have a
                            //       main output
                            info.channelCount = current_audio_io_layout
                                .main_output_channels
                                .map(NonZeroU32::get)
                                .unwrap_or_default()
                                as i32;
                            u16strlcpy(&mut info.name, &current_audio_io_layout.main_output_name());

                            kResultOk
                        } else if aux_output_idx < current_audio_io_layout.aux_output_ports.len() {
                            info.busType = K_BUS_TYPE_AUX;
                            info.channelCount = current_audio_io_layout.aux_output_ports
                                [aux_output_idx]
                                .get() as i32;
                            u16strlcpy(
                                &mut info.name,
                                &current_audio_io_layout
                                    .aux_output_name(aux_output_idx)
                                    .expect("Out of bounds auxiliary output port"),
                            );

                            kResultOk
                        } else {
                            kInvalidArgument
                        }
                    }
                    (t, d, 0)
                        if t == K_MEDIA_TYPE_EVENT
                            && d == K_BUS_DIRECTION_INPUT
                            && P::MIDI_INPUT >= MidiConfig::Basic =>
                    {
                        unsafe { *info = mem::zeroed() };

                        let info = unsafe { &mut *info };
                        info.mediaType = K_MEDIA_TYPE_EVENT;
                        info.direction = K_BUS_DIRECTION_INPUT;
                        info.channelCount = 16;
                        u16strlcpy(&mut info.name, "Note Input");
                        info.busType = K_BUS_TYPE_MAIN;
                        #[allow(clippy::unnecessary_cast)]
                        {
                            info.flags =
                                vst3::Steinberg::Vst::BusInfo_::BusFlags_::kDefaultActive as u32;
                        }
                        kResultOk
                    }
                    (t, d, 0)
                        if t == K_MEDIA_TYPE_EVENT
                            && d == K_BUS_DIRECTION_OUTPUT
                            && P::MIDI_OUTPUT >= MidiConfig::Basic =>
                    {
                        unsafe { *info = mem::zeroed() };

                        let info = unsafe { &mut *info };
                        info.mediaType = K_MEDIA_TYPE_EVENT;
                        info.direction = K_BUS_DIRECTION_OUTPUT;
                        info.channelCount = 16;
                        u16strlcpy(&mut info.name, "Note Output");
                        info.busType = K_BUS_TYPE_MAIN;
                        #[allow(clippy::unnecessary_cast)]
                        {
                            info.flags =
                                vst3::Steinberg::Vst::BusInfo_::BusFlags_::kDefaultActive as u32;
                        }
                        kResultOk
                    }
                    _ => kInvalidArgument,
                }
            })
    }

    unsafe fn getRoutingInfo(
        &self,
        in_info: *mut vst3::Steinberg::Vst::RoutingInfo,
        out_info: *mut vst3::Steinberg::Vst::RoutingInfo,
    ) -> tresult {
        check_null_ptr!(in_info, out_info);

        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IComponent::getRoutingInfo", kResultFalse, || {
                let current_audio_io_layout = self.inner.current_audio_io_layout.load();

                unsafe { *out_info = mem::zeroed() };

                let in_info = unsafe { &*in_info };
                let out_info = unsafe { &mut *out_info };
                match (in_info.mediaType, in_info.busIndex) {
                    (t, 0)
                        if t == K_MEDIA_TYPE_AUDIO
                        // We only have an IO pair when the plugin has both a main input and a main output
                        && current_audio_io_layout.main_input_channels.is_some()
                        && current_audio_io_layout.main_output_channels.is_some() =>
                    {
                        out_info.mediaType = K_MEDIA_TYPE_AUDIO;
                        out_info.busIndex = in_info.busIndex;
                        out_info.channel = in_info.channel;

                        kResultOk
                    }
                    (t, 0)
                        if t == K_MEDIA_TYPE_EVENT
                            && P::MIDI_INPUT >= MidiConfig::Basic
                            && P::MIDI_OUTPUT >= MidiConfig::Basic =>
                    {
                        out_info.mediaType = K_MEDIA_TYPE_EVENT;
                        out_info.busIndex = in_info.busIndex;
                        out_info.channel = in_info.channel;

                        kResultOk
                    }
                    _ => kResultFalse,
                }
            })
    }

    unsafe fn activateBus(
        &self,
        type_: vst3::Steinberg::Vst::MediaType,
        dir: vst3::Steinberg::Vst::BusDirection,
        index: int32,
        _state: TBool,
    ) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IComponent::activateBus", kResultFalse, || {
                let current_audio_io_layout = self.inner.current_audio_io_layout.load();

                // We don't support this, but the validator will get very angry with us if we let it know
                // that
                match (type_, dir, index) {
                    (t, d, _) if t == K_MEDIA_TYPE_AUDIO && d == K_BUS_DIRECTION_INPUT => {
                        let main_busses = if current_audio_io_layout.main_input_channels.is_some() {
                            1
                        } else {
                            0
                        };
                        let aux_busses = current_audio_io_layout.aux_input_ports.len() as i32;

                        if (0..main_busses + aux_busses).contains(&index) {
                            kResultOk
                        } else {
                            kInvalidArgument
                        }
                    }
                    (t, d, _) if t == K_MEDIA_TYPE_AUDIO && d == K_BUS_DIRECTION_OUTPUT => {
                        let main_busses = if current_audio_io_layout.main_output_channels.is_some()
                        {
                            1
                        } else {
                            0
                        };
                        let aux_busses = current_audio_io_layout.aux_output_ports.len() as i32;

                        if (0..main_busses + aux_busses).contains(&index) {
                            kResultOk
                        } else {
                            kInvalidArgument
                        }
                    }
                    (t, d, 0)
                        if t == K_MEDIA_TYPE_EVENT
                            && d == K_BUS_DIRECTION_INPUT
                            && P::MIDI_INPUT >= MidiConfig::Basic =>
                    {
                        kResultOk
                    }
                    (t, d, 0)
                        if t == K_MEDIA_TYPE_EVENT
                            && d == K_BUS_DIRECTION_OUTPUT
                            && P::MIDI_OUTPUT >= MidiConfig::Basic =>
                    {
                        kResultOk
                    }
                    _ => kInvalidArgument,
                }
            })
    }

    unsafe fn setActive(&self, state: TBool) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard("IComponent::setActive", kResultFalse, || {
            // A faulted instance does not come back to life.
            if state != 0 && self.inner.faulted.load(Ordering::SeqCst) {
                return kResultFalse;
            }

            // We could call activate in `IAudioProcessor::setup_processing()`, but REAPER will set
            // the bus arrangements between that function and this function. So to be able to handle
            // custom channel layout overrides we need to activate here.

            // The audio thread turns the program parameter's value into an index with the list's step
            // count, so the list is read on this (main) thread before anything processes
            // DELTON FORK DELTA: hpre-3b
            if state != 0 {
                self.inner.prime_program_list();
            }

            match (state != 0, self.inner.current_buffer_config.load()) {
                (true, Some(buffer_config)) => {
                    // Before initializing the plugin, make sure all smoothers are set the the default values
                    for param in self.inner.param_by_hash.values() {
                        unsafe { param._internal_update_smoother(buffer_config.sample_rate, true) };
                    }

                    let mut activate_context = self.inner.make_activate_context();
                    let audio_io_layout = self.inner.current_audio_io_layout.load();

                    // In the case a host misbehaves and tries to activate the plugin without waiting for the
                    // `process` method to finish, manually wait for that method to finish.
                    let now = Instant::now();
                    let mut result = kResultFalse;
                    loop {
                        if let Some(mut plugin) = self.inner.plugin.try_lock() {
                            if plugin.activate(
                                &audio_io_layout,
                                &buffer_config,
                                &mut activate_context,
                            ) {
                                // NOTE: We don't call `Plugin::reset()` here. The call is done in `set_process()`
                                //       instead. Otherwise we would call the function twice, and `set_process()` needs
                                //       to be called after this function before the plugin may process audio again.

                                // Likewise, make sure that the buffers are also not currently being used by the process
                                // method.
                                let now_2 = Instant::now();
                                loop {
                                    if let Ok(mut buffer_manager) =
                                        self.inner.buffer_manager.try_borrow_mut()
                                    {
                                        // This preallocates enough space so we can transform all of the host's raw
                                        // channel pointers into a set of `Buffer` objects for the plugin's main and
                                        // auxiliary IO
                                        *buffer_manager = BufferManager::for_audio_io_layout(
                                            buffer_config.max_buffer_size as usize,
                                            audio_io_layout,
                                        );

                                        result = kResultOk;

                                        break;
                                    } else if now_2.elapsed() > Duration::from_secs(1) {
                                        crate::nice_error!(
                                            "Failed to acquire lock on buffers while activating"
                                        );
                                        break;
                                    } else {
                                        std::thread::sleep(Duration::from_millis(1));
                                    }
                                }
                            }

                            break;
                        } else if now.elapsed() > Duration::from_secs(1) {
                            crate::nice_error!("Failed to acquire lock on plugin while activating");
                            break;
                        } else {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }

                    // DELTON FORK DELTA (STATUS 142): `process` refuses blocks until activation succeeded.
                    if result == kResultOk {
                        self.inner.is_activated.store(true, Ordering::SeqCst);
                    }

                    // NOTE: This needs to be dropped after the `plugin` lock to avoid deadlocks
                    drop(activate_context);

                    result
                }
                (true, None) => kResultFalse,
                (false, _) => {
                    // DELTON FORK DELTA (STATUS 142): stop `process` before the plugin is deactivated.
                    self.inner.is_activated.store(false, Ordering::SeqCst);

                    // In the case a host misbehaves and tries to activate the plugin without waiting for the
                    // `process` method to finish, manually wait for that method to finish.
                    let now = Instant::now();
                    loop {
                        if let Some(mut plugin) = self.inner.plugin.try_lock() {
                            plugin.deactivate();
                            break;
                        } else if now.elapsed() > Duration::from_secs(1) {
                            crate::nice_error!(
                                "Failed to acquire lock on plugin while deactivating"
                            );
                            break;
                        } else {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }

                    kResultOk
                }
            }
        })
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        use vst3::Steinberg::IBStream_::IStreamSeekMode_::*;

        check_null_ptr!(state);

        // DELTON FORK DELTA: hqk-2
        self.inner.guard("IComponent::setState", kResultFalse, || {
            let state = unsafe { ComRef::from_raw(state).unwrap() };

            // We need to know how large the state is before we can read it. The current position can be
            // zero, but it can also be something else. Bitwig prepends the preset header in the stream,
            // while some other hosts don't expose that to the plugin.
            let mut current_pos = 0;
            let mut eof_pos = 0;
            if unsafe {
                state.tell(&mut current_pos) != kResultOk
                    || state.seek(0, kIBSeekEnd as int32, &mut eof_pos) != kResultOk
                    || state.seek(current_pos, kIBSeekSet as int32, std::ptr::null_mut())
                        != kResultOk
            } {
                crate::nice_debug_assert_failure!("Could not get the stream length");
                return kResultFalse;
            }

            let stream_byte_size = (eof_pos - current_pos) as i32;
            let mut num_bytes_read = 0;

            let mut read_buffer: Vec<u8> = Vec::new();

            if read_buffer
                .try_reserve_exact(stream_byte_size as usize)
                .is_err()
            {
                crate::nice_error!(
                    "Failed to load state: Failed to allocate buffer for state stream"
                );
                return kResultFalse;
            }

            unsafe {
                state.read(
                    read_buffer.as_mut_ptr() as *mut c_void,
                    read_buffer.capacity() as i32,
                    &mut num_bytes_read,
                );
            }
            unsafe { read_buffer.set_len(num_bytes_read as usize) };

            // If the size is zero, some hosts will always return `kResultFalse` even if the read was
            // 'successful', so we can't check the return value but we can check the number of bytes
            // read.
            if read_buffer.len() != stream_byte_size as usize {
                crate::nice_debug_assert_failure!("Unexpected stream length");
                return kResultFalse;
            }

            match unsafe { state::deserialize_json(&read_buffer) } {
                Some(mut state) => {
                    if self.inner.set_state_inner(&mut state) {
                        crate::nice_trace!("Loaded state ({} bytes)", read_buffer.len());
                        kResultOk
                    } else {
                        kResultFalse
                    }
                }
                None => kResultFalse,
            }
        })
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        check_null_ptr!(state);

        // DELTON FORK DELTA: hqk-2
        self.inner.guard("IComponent::getState", kResultFalse, || {
            let state = unsafe { ComRef::from_raw(state).unwrap() };

            let serialized = unsafe {
                state::serialize_json::<P>(
                    self.inner.params.clone(),
                    state::make_params_iter(
                        &self.inner.param_by_hash,
                        &self.inner.param_id_to_hash,
                    ),
                )
            };
            match serialized {
                Ok(serialized) => {
                    let mut num_bytes_written = 0;
                    let result = unsafe {
                        state.write(
                            serialized.as_ptr() as *mut c_void,
                            serialized.len() as i32,
                            &mut num_bytes_written,
                        )
                    };

                    crate::nice_debug_assert_eq!(result, kResultOk);
                    crate::nice_debug_assert_eq!(num_bytes_written as usize, serialized.len());

                    crate::nice_trace!("Saved state ({} bytes)", serialized.len());

                    kResultOk
                }
                Err(err) => {
                    crate::nice_debug_assert_failure!("Could not save state: {:#}", err);
                    kResultFalse
                }
            }
        })
    }
}

// DELTON FORK DELTA: hpre-3
impl<P: Vst3Plugin> Wrapper<P> {
    /// 1 when the wrapper has the program list and the program parameter, else 0.
    fn num_program_params(&self) -> i32 {
        i32::from(self.inner.has_programs())
    }

    /// 1 when the wrapper has a program list (presets, or key names alone), else 0.
    // DELTON FORK DELTA: keylab-1
    fn num_program_lists(&self) -> i32 {
        i32::from(self.inner.has_program_list())
    }

    /// 48 when the wrapper has the hidden MIDI bank select / program change parameters (hpre-3b),
    /// else 0. They come right after the program parameter.
    fn num_midi_preset_params(&self) -> i32 {
        if self.inner.has_midi_preset_params() {
            VST3_MIDI_PRESET_NUM_PARAMS as i32
        } else {
            0
        }
    }

    /// Program `index`'s name in the program list: the cached name, or the plugin's name for the
    /// one program of an empty list (which loads nothing). An index past the list is empty.
    fn program_name(&self, index: usize) -> String {
        self.inner
            .with_program_list(|list| {
                if list.names.is_empty() {
                    (index == 0).then(|| P::NAME.to_string())
                } else {
                    list.names.get(index).cloned()
                }
            })
            .flatten()
            .unwrap_or_default()
    }
}

impl<P: Vst3Plugin> IEditControllerTrait for Wrapper<P> {
    unsafe fn setComponentState(&self, _state: *mut IBStream) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IEditController::setComponentState", kResultFalse, || {
                // We have a single file component, so we don't need to do anything here
                kResultOk
            })
    }

    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IEditController::setState", kResultFalse, || {
                // We don't store any separate state here. The plugin's state will have been restored
                // through the component. Calling that same function here will likely lead to duplicate
                // state restores
                kResultOk
            })
    }

    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IEditController::getState", kResultFalse, || {
                // Same for this function
                kResultOk
            })
    }

    unsafe fn getParameterCount(&self) -> int32 {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IEditController::getParameterCount", 0, || {
                // DELTON FORK DELTA: hpre-3
                // The program parameter comes right after the plugin's own parameters
                let num_params = self.inner.param_hashes.len() as i32
                    + self.num_program_params()
                    + self.num_midi_preset_params();

                // We need to add a whole bunch of parameters if the plugin accepts MIDI CCs
                if P::MIDI_INPUT >= MidiConfig::MidiCCs {
                    num_params + VST3_MIDI_NUM_PARAMS as i32
                } else {
                    num_params
                }
            })
    }

    unsafe fn getParameterInfo(&self, param_index: int32, info: *mut ParameterInfo) -> tresult {
        check_null_ptr!(info);

        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IEditController::getParameterInfo", kResultFalse, || {
                // DELTON FORK DELTA: hpre-3: this was `param_index > count`, which let an index one past
                // the end through (and then panicked indexing `param_hashes`)
                if param_index < 0 || param_index >= unsafe { self.getParameterCount() } {
                    return kInvalidArgument;
                }

                unsafe { *info = std::mem::zeroed() };
                let info = unsafe { &mut *info };

                // If the parameter is a generated MIDI CC/channel pressure/pitch bend then it needs to be
                // handled separately
                let num_actual_params = self.inner.param_hashes.len() as i32;
                // DELTON FORK DELTA: hpre-3
                let num_program_params = self.num_program_params();
                let num_midi_preset_params = self.num_midi_preset_params();
                if num_program_params == 1 && param_index == num_actual_params {
                    info.id = VST3_PROGRAM_PARAM_ID;
                    u16strlcpy(&mut info.title, "Program");
                    u16strlcpy(&mut info.shortTitle, "Program");
                    info.stepCount = self.inner.program_step_count();
                    info.defaultNormalizedValue = 0.0;
                    info.unitId = kRootUnitId;
                    // Not `kCanAutomate`: a project does not record preset changes as automation
                    info.flags = ParameterFlags_::kIsProgramChange | ParameterFlags_::kIsList;
                } else if num_midi_preset_params > 0
                    && param_index > num_actual_params
                    && param_index <= num_actual_params + num_midi_preset_params
                {
                    // DELTON FORK DELTA: hpre-3b: the hidden MIDI bank select / program change
                    // parameters, per channel: bank MSB, bank LSB, program
                    let relative = (param_index - num_actual_params - num_program_params) as u32;
                    let channel = relative / 3;
                    let name = match relative % 3 {
                        0 => format!("MIDI Ch. {} Bank MSB", channel + 1),
                        1 => format!("MIDI Ch. {} Bank LSB", channel + 1),
                        _ => format!("MIDI Ch. {} Program", channel + 1),
                    };

                    info.id = midi_preset_param_id(channel as u8, (relative % 3) as u8);
                    u16strlcpy(&mut info.title, &name);
                    u16strlcpy(&mut info.shortTitle, &name);
                    info.stepCount = 127;
                    info.unitId = kRootUnitId;
                    info.flags = ParameterFlags_::kIsReadOnly | (1 << 4); // kIsHidden
                } else if P::MIDI_INPUT >= MidiConfig::MidiCCs
                    && param_index
                        >= num_actual_params + num_program_params + num_midi_preset_params
                {
                    let midi_param_relative_idx = (param_index
                        - num_actual_params
                        - num_program_params
                        - num_midi_preset_params)
                        as u32;
                    // This goes up to 130 for the 128 CCs followed by channel pressure and pitch bend
                    let midi_cc = midi_param_relative_idx % VST3_MIDI_CCS;
                    let midi_channel = midi_param_relative_idx / VST3_MIDI_CCS;
                    let name = match midi_cc {
                        // kAfterTouch
                        128 => format!("MIDI Ch. {} Channel Pressure", midi_channel + 1),
                        // kPitchBend
                        129 => format!("MIDI Ch. {} Pitch Bend", midi_channel + 1),
                        n => format!("MIDI Ch. {} CC {}", midi_channel + 1, n),
                    };

                    info.id = VST3_MIDI_PARAMS_START + midi_param_relative_idx;
                    u16strlcpy(&mut info.title, &name);
                    u16strlcpy(&mut info.shortTitle, &name);
                    info.flags = ParameterFlags_::kIsReadOnly | (1 << 4); // kIsHidden
                } else {
                    let param_hash = &self.inner.param_hashes[param_index as usize];
                    let param_unit = &self
                        .inner
                        .param_units
                        .get_vst3_unit_id(*param_hash)
                        .expect("Inconsistent parameter data");
                    let param_ptr = &self.inner.param_by_hash[param_hash];
                    let default_value = unsafe { param_ptr.default_normalized_value() };
                    let flags = unsafe { param_ptr.flags() };
                    let automatable = !flags.contains(ParamFlags::NON_AUTOMATABLE);
                    let hidden = flags.contains(ParamFlags::HIDDEN);
                    let is_bypass = flags.contains(ParamFlags::BYPASS);

                    info.id = *param_hash;
                    u16strlcpy(&mut info.title, unsafe { param_ptr.name() });
                    u16strlcpy(&mut info.shortTitle, unsafe { param_ptr.name() });
                    u16strlcpy(&mut info.units, unsafe { param_ptr.unit() });
                    info.stepCount = unsafe { param_ptr.step_count().unwrap_or(0) } as i32;
                    info.defaultNormalizedValue = default_value as f64;
                    info.unitId = *param_unit;
                    info.flags = 0;
                    if automatable && !hidden {
                        info.flags |= ParameterFlags_::kCanAutomate;
                    }
                    if hidden {
                        info.flags |= ParameterFlags_::kIsReadOnly | (1 << 4); // kIsHidden
                    }
                    if is_bypass {
                        info.flags |= ParameterFlags_::kIsBypass;
                    }
                }

                kResultOk
            })
    }

    unsafe fn getParamStringByValue(
        &self,
        id: ParamID,
        value_normalized: ParamValue,
        string: *mut String128,
    ) -> tresult {
        check_null_ptr!(string);

        // DELTON FORK DELTA: hqk-2
        self.inner.guard(
            "IEditController::getParamStringByValue",
            kResultFalse,
            || {
                let dest = unsafe { &mut *(string) };

                // DELTON FORK DELTA: hpre-3
                if id == VST3_PROGRAM_PARAM_ID && self.inner.has_programs() {
                    let step_count = self.inner.program_step_count();
                    let name =
                        self.program_name(program_from_normalized(value_normalized, step_count));
                    u16strlcpy(dest, &name);
                    return kResultOk;
                }

                // TODO: We don't implement these methods at all for our generated MIDI CC parameters,
                //       should be fine right? They should be hidden anyways.
                match self.inner.param_by_hash.get(&id) {
                    Some(param_ptr) => {
                        unsafe {
                            u16strlcpy(
                                dest,
                                &param_ptr
                                    .normalized_value_to_string(value_normalized as f32, false),
                            );
                        }

                        kResultOk
                    }
                    _ => kInvalidArgument,
                }
            },
        )
    }

    unsafe fn getParamValueByString(
        &self,
        id: ParamID,
        string: *mut TChar,
        value_normalized: *mut ParamValue,
    ) -> tresult {
        check_null_ptr!(string, value_normalized);

        // DELTON FORK DELTA: hqk-2
        self.inner.guard(
            "IEditController::getParamValueByString",
            kResultFalse,
            || {
                let string =
                    match unsafe { U16CStr::from_ptr_str(string as *const u16).to_string() } {
                        Ok(s) => s,
                        Err(_) => return kInvalidArgument,
                    };

                // DELTON FORK DELTA: hpre-3: the program's name, or its number
                if id == VST3_PROGRAM_PARAM_ID && self.inner.has_programs() {
                    let step_count = self.inner.program_step_count();
                    let count = step_count as usize + 1;
                    let index = (0..count)
                        .find(|&i| self.program_name(i) == string)
                        .or_else(|| string.trim().parse::<usize>().ok().filter(|&i| i < count));
                    return match index {
                        Some(index) => {
                            unsafe { *value_normalized = program_to_normalized(index, step_count) };
                            kResultOk
                        }
                        None => kResultFalse,
                    };
                }

                match self.inner.param_by_hash.get(&id) {
                    Some(param_ptr) => {
                        let value = match unsafe { param_ptr.string_to_normalized_value(&string) } {
                            Some(v) => v as f64,
                            None => return kResultFalse,
                        };
                        unsafe { *value_normalized = value };

                        kResultOk
                    }
                    _ => kInvalidArgument,
                }
            },
        )
    }

    unsafe fn normalizedParamToPlain(
        &self,
        id: ParamID,
        value_normalized: ParamValue,
    ) -> ParamValue {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IEditController::normalizedParamToPlain", 0.0, || {
                // DELTON FORK DELTA: hpre-3: the plain value is the program's index
                if id == VST3_PROGRAM_PARAM_ID && self.inner.has_programs() {
                    return program_from_normalized(
                        value_normalized,
                        self.inner.program_step_count(),
                    ) as f64;
                }

                match self.inner.param_by_hash.get(&id) {
                    Some(param_ptr) => unsafe {
                        param_ptr.preview_plain(value_normalized as f32) as f64
                    },
                    _ => value_normalized,
                }
            })
    }

    unsafe fn plainParamToNormalized(&self, id: ParamID, plain_value: ParamValue) -> ParamValue {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IEditController::plainParamToNormalized", 0.0, || {
                // DELTON FORK DELTA: hpre-3
                if id == VST3_PROGRAM_PARAM_ID && self.inner.has_programs() {
                    let index = if plain_value.is_nan() || plain_value < 0.0 {
                        0
                    } else {
                        plain_value.round() as usize
                    };
                    return program_to_normalized(index, self.inner.program_step_count());
                }

                match self.inner.param_by_hash.get(&id) {
                    Some(param_ptr) => unsafe {
                        param_ptr.preview_normalized(plain_value as f32) as f64
                    },
                    _ => plain_value,
                }
            })
    }

    unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IEditController::getParamNormalized", 0.0, || {
                // DELTON FORK DELTA: hpre-3: the current preset's place in the list (0 with none)
                if id == VST3_PROGRAM_PARAM_ID
                    && let Some(host_presets) = self.inner.host_presets.get()
                {
                    let current = host_presets.current_program().unwrap_or(0);
                    return program_to_normalized(current, self.inner.program_step_count());
                }

                // DELTON FORK DELTA: hpre-3b: the MIDI bank select / program change parameters hold no value
                if self.inner.has_midi_preset_params() && midi_preset_param(id).is_some() {
                    return 0.0;
                }

                match self.inner.param_by_hash.get(&id) {
                    Some(param_ptr) => unsafe { param_ptr.modulated_normalized_value() as f64 },
                    _ => 0.5,
                }
            })
    }

    unsafe fn setParamNormalized(&self, id: ParamID, value: ParamValue) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IEditController::setParamNormalized", kResultFalse, || {
                // If the plugin is currently processing audio, then this parameter change will also be sent
                // to the process function
                if self.inner.is_processing.load(Ordering::SeqCst) {
                    return kResultOk;
                }

                // DELTON FORK DELTA: hpre-3: setting the program parameter loads the program, as a host
                // load. This is the main thread and nothing is processing, so it happens now.
                if id == VST3_PROGRAM_PARAM_ID && self.inner.has_programs() {
                    if !value.is_finite() {
                        return kInvalidArgument;
                    }
                    self.inner.load_program_from_value(value);
                    return kResultOk;
                }

                // DELTON FORK DELTA: hpre-3b: the MIDI bank select / program change parameters only act
                // inside `process`; the host setting them from the UI does nothing
                if self.inner.has_midi_preset_params() && midi_preset_param(id).is_some() {
                    return kResultOk;
                }

                let sample_rate = self
                    .inner
                    .current_buffer_config
                    .load()
                    .map(|c| c.sample_rate);
                self.inner
                    .set_normalized_value_by_hash(id, value as f32, sample_rate)
            })
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IEditController::setComponentHandler", kResultFalse, || {
                *self.inner.component_handler.borrow_mut() =
                    unsafe { ComRef::from_raw(handler) }.map(|r| r.to_com_ptr());

                kResultOk
            })
    }

    unsafe fn createView(&self, _name: FIDString) -> *mut IPlugView {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IEditController::createView", std::ptr::null_mut(), || {
                #[cfg(not(feature = "editor"))]
                return std::ptr::null_mut();

                // Without specialization this is the least redundant way to check if the plugin has an
                // editor. The default implementation returns a None here.
                #[cfg(feature = "editor")]
                match self.inner.editor.borrow().as_ref() {
                    Some(editor) => {
                        use vst3::ComWrapper;

                        use crate::wrapper::vst3::view::WrapperView;

                        let view = ComWrapper::new(WrapperView::new(
                            Arc::downgrade(&self.inner),
                            Arc::downgrade(editor),
                        ));
                        let plug_view_ptr = view.to_com_ptr::<IPlugView>().unwrap().into_raw();
                        *self.inner.plug_view.write() = Some(view);
                        plug_view_ptr
                    }
                    None => std::ptr::null_mut(),
                }
            })
    }
}

impl<P: Vst3Plugin> IAudioProcessorTrait for Wrapper<P> {
    unsafe fn setBusArrangements(
        &self,
        inputs: *mut SpeakerArrangement,
        num_ins: int32,
        outputs: *mut SpeakerArrangement,
        num_outs: int32,
    ) -> tresult {
        check_null_ptr!(inputs, outputs);

        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IAudioProcessor::setBusArrangements", kResultFalse, || {
                // Why are these signed integers again?
                if num_ins < 0 || num_outs < 0 {
                    return kInvalidArgument;
                }

                // nice-plug no longer supports flexible IO layouts. Instead we'll try to find an audio IO
                // layout that matches the host's requested layout.
                // DELTON FORK DELTA: vst3fix-1 (DEFECTS 248): the matching is `layout_matches`; it skips
                // the main output check for a layout without a main output, as the input side always did.
                // SAFETY: The host passes `num_ins` and `num_outs` arrangements, both counts were checked
                // to be non-negative above, and both pointers were checked for null.
                let inputs = unsafe { std::slice::from_raw_parts(inputs, num_ins as usize) };
                let outputs = unsafe { std::slice::from_raw_parts(outputs, num_outs as usize) };
                let matching_layout = P::AUDIO_IO_LAYOUTS
                    .iter()
                    .find(|layout| layout_matches(layout, inputs, outputs))
                    .copied();

                match matching_layout {
                    Some(layout) => {
                        // This layout is used from hereon onwards, at least until this function is called
                        // again
                        self.inner.current_audio_io_layout.store(layout);

                        kResultOk
                    }
                    None => kResultFalse,
                }
            })
    }

    unsafe fn getBusArrangement(
        &self,
        dir: BusDirection,
        index: i32,
        arr: *mut SpeakerArrangement,
    ) -> tresult {
        check_null_ptr!(arr);

        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IAudioProcessor::getBusArrangement", kResultFalse, || {
                let channel_count_to_map = |count| match count {
                    0 => vst3::Steinberg::Vst::SpeakerArr::kEmpty,
                    1 => vst3::Steinberg::Vst::SpeakerArr::kMono,
                    2 => vst3::Steinberg::Vst::SpeakerArr::kStereo,
                    5 => vst3::Steinberg::Vst::SpeakerArr::k50,
                    6 => vst3::Steinberg::Vst::SpeakerArr::k51,
                    7 => vst3::Steinberg::Vst::SpeakerArr::k70Cine,
                    8 => vst3::Steinberg::Vst::SpeakerArr::k71Cine,
                    n => {
                        crate::nice_debug_assert_failure!(
                            "No defined layout for {} channels, making something up on the spot...",
                            n
                        );
                        (1 << n) - 1
                    }
                };

                let current_audio_io_layout = self.inner.current_audio_io_layout.load();
                let num_channels = if dir == K_BUS_DIRECTION_INPUT {
                    let has_main_input = current_audio_io_layout.main_input_channels.is_some();
                    let aux_input_start_idx = if has_main_input { 1 } else { 0 };
                    let aux_input_idx = (index - aux_input_start_idx).max(0) as usize;
                    if index == 0 && has_main_input {
                        current_audio_io_layout.main_input_channels.unwrap().get()
                    } else if aux_input_idx < current_audio_io_layout.aux_input_ports.len() {
                        current_audio_io_layout.aux_input_ports[aux_input_idx].get()
                    } else {
                        return kInvalidArgument;
                    }
                } else if dir == K_BUS_DIRECTION_OUTPUT {
                    let has_main_output = current_audio_io_layout.main_output_channels.is_some();
                    let aux_output_start_idx = if has_main_output { 1 } else { 0 };
                    let aux_output_idx = (index - aux_output_start_idx).max(0) as usize;
                    if index == 0 && has_main_output {
                        current_audio_io_layout.main_output_channels.unwrap().get()
                    } else if aux_output_idx < current_audio_io_layout.aux_output_ports.len() {
                        current_audio_io_layout.aux_output_ports[aux_output_idx].get()
                    } else {
                        return kInvalidArgument;
                    }
                } else {
                    return kInvalidArgument;
                };
                let channel_map = channel_count_to_map(num_channels);

                crate::nice_debug_assert_eq!(num_channels, channel_map.count_ones());
                unsafe { *arr = channel_map };

                kResultOk
            })
    }

    unsafe fn canProcessSampleSize(&self, symbolic_sample_size: int32) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard(
            "IAudioProcessor::canProcessSampleSize",
            kResultFalse,
            || {
                if symbolic_sample_size == K_SYMBOLIC_SAMPLE_SIZE_32 {
                    kResultOk
                } else {
                    kResultFalse
                }
            },
        )
    }

    unsafe fn getLatencySamples(&self) -> uint32 {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IAudioProcessor::getLatencySamples", 0, || {
                self.inner.current_latency.load(Ordering::SeqCst)
            })
    }

    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        check_null_ptr!(setup);

        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IAudioProcessor::setupProcessing", kResultFalse, || {
                // There's no special handling for offline processing at the moment
                let setup = unsafe { &*setup };
                crate::nice_debug_assert_eq!(setup.symbolicSampleSize, K_SYMBOLIC_SAMPLE_SIZE_32);

                // This is needed when activating the plugin and when restoring state
                // DELTON FORK DELTA: vst3fix-1 (DEFECTS 157): the mode is mapped before the config is
                // stored, so `activate` gets this setup's mode, not the previous one.
                let buffer_config = buffer_config_for_setup(setup);
                self.inner.current_buffer_config.store(Some(buffer_config));
                self.inner
                    .current_process_mode
                    .store(buffer_config.process_mode);

                // Initializing the plugin happens in `IAudioProcessor::set_active()` because the host may
                // still change the channel layouts at this point

                kResultOk
            })
    }

    unsafe fn setProcessing(&self, state: TBool) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard("IAudioProcessor::setProcessing", kResultFalse, || {
            let state = state != 0;

            // Always reset the processing status when the plugin gets activated or deactivated
            self.inner.last_process_status.store(ProcessStatus::Normal);
            self.inner.is_processing.store(state, Ordering::SeqCst);

            // This function is also used to reset buffers on the plugin, so we should do the same
            // thing. We don't call `reset()` in `setup_processing()` for that same reason.
            if state {
                // HACK: See the comment in `IComponent::setActive()`. This is needed to work around
                //       Ardour bugs.
                let mut plugin = match self.inner.plugin.try_lock() {
                    Some(plugin) => plugin,
                    None => {
                        crate::nice_debug_assert_failure!(
                            "The host tried to call IAudioProcessor::setProcessing(true) during a \
                             reentrent call to IComponent::setActive(true), returning kResultOk. If \
                             this is Ardour then it will still call \
                             IAudioProcessor::setProcessing(true) later and everything will be fine. \
                             Hopefully."
                        );
                        return kResultOk;
                    }
                };

                process_wrapper(|| plugin.reset());
            }

            // We don't have any special handling for suspending and resuming plugins, yet
            kResultOk
        })
    }

    // Clippy doesn't understand our `event_start_idx`
    #[allow(clippy::mut_range_bound)]
    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        check_null_ptr!(data);

        // DELTON FORK DELTA: hqk-2: a faulted instance (an earlier panic at this boundary) is
        // silent until the host removes it.
        if self.inner.faulted.load(Ordering::SeqCst) {
            silence_outputs_guarded(data);
            return kResultOk;
        }

        // DELTON FORK DELTA: hqk-2
        self.inner.guard_with(
            "IAudioProcessor::process",
            || {
                silence_outputs_guarded(data);
                kResultOk
            },
            || {
                // Panic on allocations if the `assert_process_allocs` feature has been enabled, and make
                // sure that FTZ is set up correctly
                process_wrapper(|| {
                    // We need to handle incoming automation first
                    let data = unsafe { &*data };

                    // DELTON FORK DELTA (STATUS 142): a host may process before setActive(true) (FL's
                    // Patcher does). The old expect() panicked inside an extern "system" fn, which cannot
                    // unwind, and aborted the host. Output silence and refuse the block, as the CLAP
                    // wrapper does.
                    let buffer_config = match self.inner.current_buffer_config.load() {
                        Some(buffer_config) if self.inner.is_activated.load(Ordering::SeqCst) => {
                            buffer_config
                        }
                        _ => {
                            if data.numSamples > 0 && !data.outputs.is_null() && data.numOutputs > 0 {
                                for bus_idx in 0..data.numOutputs as usize {
                                    let bus = unsafe { &*data.outputs.add(bus_idx) };
                                    let channels = unsafe { bus.__field0.channelBuffers32 };
                                    if channels.is_null() {
                                        continue;
                                    }
                                    for channel_idx in 0..bus.numChannels.max(0) as usize {
                                        let samples = unsafe { *channels.add(channel_idx) };
                                        if !samples.is_null() {
                                            unsafe {
                                                std::slice::from_raw_parts_mut(
                                                    samples,
                                                    data.numSamples as usize,
                                                )
                                            }
                                            .fill(0.0);
                                        }
                                    }
                                }
                            }
                            return kResultFalse;
                        }
                    };
                    let sample_rate = buffer_config.sample_rate;

                    crate::nice_debug_assert!(data.numInputs >= 0 && data.numOutputs >= 0);
                    crate::nice_debug_assert_eq!(data.symbolicSampleSize, K_SYMBOLIC_SAMPLE_SIZE_32);
                    crate::nice_debug_assert!(data.numSamples >= 0);

                    let total_buffer_len = data.numSamples as usize;
                    // DELTON FORK DELTA: dfix-fork-2: a host may send a block longer than the maximum
                    // it set up. The plugin gets it in pieces no longer than that maximum.
                    let max_block_len = (buffer_config.max_buffer_size as usize).max(1);
                    let is_cut_block = total_buffer_len > max_block_len;

                    let current_audio_io_layout = self.inner.current_audio_io_layout.load();
                    let has_main_input = current_audio_io_layout.main_input_channels.is_some();
                    let has_main_output = current_audio_io_layout.main_output_channels.is_some();
                    let aux_input_start_idx = if has_main_input { 1 } else { 0 };
                    let aux_output_start_idx = if has_main_output { 1 } else { 0 };

                    // NOTE: VST3 hosts may trigger a 'parameter flush' by calling the process function for
                    //       0 input samples. If this is the case then we'll only handle events and skip all
                    //       audio processing. Some hosts, like Ableton Live, implement this in a broken way
                    //       and instead only set the number of channels to 0. In that case the
                    //       'buffer_is_valid' check from below should still prevent audio processing.
                    let mut is_param_flush = total_buffer_len == 0;
                    if (data.numOutputs == 0 || data.outputs.is_null())
                        && (has_main_output || !current_audio_io_layout.aux_output_ports.is_empty())
                    {
                        is_param_flush = true;
                    }

                    // If `P::SAMPLE_ACCURATE_AUTOMATION` is set, then we'll split up the audio buffer into
                    // chunks whenever a parameter change occurs. To do that, we'll store all of those
                    // parameter changes in a vector. Otherwise all parameter changes are handled right here
                    // and now. We'll also need to store the note events in the same vector because MIDI CC
                    // messages are sent through parameter changes. This vector gets sorted at the end so we
                    // can treat it as a sort of queue.
                    let mut process_events = self.inner.process_events.borrow_mut();
                    process_events.clear();
                    // DELTON FORK DELTA
                    if P::RAW_PARAM_AUTOMATION {
                        self.inner.raw_automation.borrow_mut().clear();
                    }
                    // DELTON FORK DELTA: mout-2
                    self.inner.raw_sysex.borrow_mut().clear();
                    self.inner.raw_sysex_out.borrow_mut().clear();

                    // DELTON FORK DELTA: hpre-3b
                    let mut midi_preset_changes = self.inner.midi_preset_changes.borrow_mut();
                    midi_preset_changes.clear();

                    let push_process_event = |process_events: &mut AtomicRefMut<Vec<ProcessEvent<P>>>,
                                              event: ProcessEvent<P>| {
                        permit_alloc(|| {
                            // In the rare case the host sends a very large amount of events at once, there
                            // is not much we can do except to just accept the allocation.
                            if process_events.len() == process_events.capacity() {
                                crate::nice_warn!(
                                    "Input event buffer filled up! This will cause an allocation."
                                );
                            }

                            // Make sure events are (stable) sorted by timing. The majority of the time hosts
                            // will send events in order, so sorting like this shouldn't be too much of a
                            // performance hit.
                            //
                            // NOTE: It's important that this sort is stable, because parameter changes need to be
                            //       processed before note events. Otherwise you'll get out of bounds note events
                            //       with block splitting when the note event occurs at one index after the end (or
                            //       on the exclusive end index) of the block.
                            if let Some(last_event) = process_events.last() {
                                if event.timing() >= last_event.timing() {
                                    process_events.push(event);
                                } else {
                                    let insert_i =
                                        process_events.partition_point(|x| x.timing() <= event.timing());
                                    process_events.insert(insert_i, event);
                                }
                            } else {
                                process_events.push(event);
                            }
                        });
                    };

                    // First we'll go through the parameter changes. This may also include MIDI CC messages
                    // if the plugin supports those
                    if let Some(param_changes) = unsafe { ComRef::from_raw(data.inputParameterChanges) } {
                        let num_param_queues = unsafe { param_changes.getParameterCount() };
                        for change_queue_idx in 0..num_param_queues {
                            if let Some(param_change_queue) = unsafe {
                                ComRef::from_raw(param_changes.getParameterData(change_queue_idx))
                            } {
                                let param_hash = unsafe { param_change_queue.getParameterId() };
                                let num_changes = unsafe { param_change_queue.getPointCount() };
                                if num_changes <= 0 {
                                    continue;
                                }

                                let mut sample_offset = 0i32;
                                let mut value = 0.0f64;
                                // DELTON FORK DELTA: hpre-3: the program parameter's last point in this
                                // queue
                                let mut program_value: Option<f64> = None;
                                for change_idx in 0..num_changes {
                                    if unsafe {
                                        param_change_queue.getPoint(
                                            change_idx,
                                            &mut sample_offset,
                                            &mut value,
                                        ) == kResultOk
                                    } {
                                        // Later this timing will be compensated for block splits by calling
                                        // `event.subtract_timing(block_start)` before it is passed to the
                                        // plugin. Out of bounds events are clamped to the buffer>
                                        let timing = clamp_input_event_timing(
                                            sample_offset as u32,
                                            total_buffer_len as u32,
                                        );
                                        let raw_value = value;
                                        let value = value as f32;

                                        // DELTON FORK DELTA: hpre-3: the program parameter loads a
                                        // preset on the main thread. It never reaches the plugin's
                                        // parameters, `raw_automation` or the process events. The queue's
                                        // points are in time order, so the last one is the one that stays.
                                        if param_hash == VST3_PROGRAM_PARAM_ID && self.inner.has_programs()
                                        {
                                            program_value = Some(raw_value);
                                            continue;
                                        }

                                        // DELTON FORK DELTA: hpre-3b: MIDI bank select and program change
                                        // have hidden parameters of their own. They are collected and
                                        // applied in sample offset order below, and never reach the
                                        // plugin's parameters, `raw_automation` or the process events
                                        // (bank select reaches a `MidiCCs` plugin as `MidiCC` events).
                                        if self.inner.has_midi_preset_params()
                                            && let Some((channel, k)) = midi_preset_param(param_hash)
                                        {
                                            let seq = midi_preset_changes.len() as u32;
                                            permit_alloc(|| {
                                                midi_preset_changes.push(MidiPresetChange {
                                                    timing,
                                                    k,
                                                    channel,
                                                    seq,
                                                    value: raw_value,
                                                })
                                            });
                                            if P::MIDI_INPUT >= MidiConfig::MidiCCs && k < 2 {
                                                push_process_event(
                                                    &mut process_events,
                                                    ProcessEvent::NoteEvent(NoteEvent::MidiCC {
                                                        timing,
                                                        channel,
                                                        cc: if k == 0 { 0 } else { 32 },
                                                        value,
                                                    }),
                                                );
                                            }
                                            continue;
                                        }

                                        // MIDI CC messages, channel pressure, and pitch bend are also sent
                                        // as parameter changes
                                        if P::MIDI_INPUT >= MidiConfig::MidiCCs
                                            && (VST3_MIDI_PARAMS_START..VST3_MIDI_PARAMS_END)
                                                .contains(&param_hash)
                                        {
                                            let midi_param_relative_idx =
                                                param_hash - VST3_MIDI_PARAMS_START;
                                            // This goes up to 130 for the 128 CCs followed by channel pressure and pitch bend
                                            let midi_cc = (midi_param_relative_idx % VST3_MIDI_CCS) as u8;
                                            let midi_channel =
                                                (midi_param_relative_idx / VST3_MIDI_CCS) as u8;

                                            push_process_event(
                                                &mut process_events,
                                                ProcessEvent::NoteEvent(match midi_cc {
                                                    // kAfterTouch
                                                    128 => NoteEvent::MidiChannelPressure {
                                                        timing,
                                                        channel: midi_channel,
                                                        pressure: value,
                                                    },
                                                    // kPitchBend
                                                    129 => NoteEvent::MidiPitchBend {
                                                        timing,
                                                        channel: midi_channel,
                                                        value,
                                                    },
                                                    n => NoteEvent::MidiCC {
                                                        timing,
                                                        channel: midi_channel,
                                                        cc: n,
                                                        value,
                                                    },
                                                }),
                                            );
                                        } else {
                                            // DELTON FORK DELTA
                                            if P::RAW_PARAM_AUTOMATION
                                                && let Some(&ptr) =
                                                    self.inner.param_by_hash.get(&param_hash)
                                            {
                                                self.inner.raw_automation.borrow_mut().push(
                                                    ParamAutomationPoint {
                                                        timing,
                                                        param: ptr,
                                                        normalized_value: value,
                                                    },
                                                );
                                            }
                                            // DELTON FORK DELTA: dfix-fork-2: also for a cut
                                            // block, where each change belongs to one piece
                                            if P::SAMPLE_ACCURATE_AUTOMATION || is_cut_block {
                                                push_process_event(
                                                    &mut process_events,
                                                    ProcessEvent::ParameterChange {
                                                        timing,
                                                        hash: param_hash,
                                                        normalized_value: value,
                                                    },
                                                );
                                            } else {
                                                self.inner.set_normalized_value_by_hash(
                                                    param_hash,
                                                    value,
                                                    Some(sample_rate),
                                                );
                                            }
                                        }
                                    }
                                }
                                // DELTON FORK DELTA: hpre-3
                                if let Some(program_value) = program_value {
                                    self.inner.post_program_change(program_value);
                                }
                            }
                        }
                    }

                    // DELTON FORK DELTA: hpre-3b: the bank select and program change parameters' changes,
                    // in order: offset, then bank before program
                    if !midi_preset_changes.is_empty() {
                        self.inner
                            .apply_midi_preset_changes(&mut midi_preset_changes);
                    }

                    // DELTON FORK DELTA
                    if P::RAW_PARAM_AUTOMATION {
                        self.inner.raw_automation.borrow_mut().sort_by_timing();
                    }

                    // Then we'll add all of our input events
                    if P::MIDI_INPUT >= MidiConfig::Basic {
                        let mut note_expression_controller =
                            self.inner.note_expression_controller.borrow_mut();
                        if let Some(events) = unsafe { ComRef::from_raw(data.inputEvents) } {
                            let num_events = unsafe { events.getEventCount() };

                            fn voice_from_i32(v: i32) -> VoiceID {
                                if v >= 0 {
                                    VoiceID::ID(v)
                                } else {
                                    VoiceID::Wildcard
                                }
                            }
                            fn channel_from_i16(c: i16) -> Channel {
                                if (0..=15).contains(&c) {
                                    Channel::Number(c as u8)
                                } else {
                                    Channel::Wildcard
                                }
                            }
                            fn key_from_i16(k: i16) -> Key {
                                if (0..=127).contains(&k) {
                                    Key::Number(k as u8)
                                } else {
                                    Key::Wildcard
                                }
                            }

                            let mut event: MaybeUninit<_> = MaybeUninit::uninit();
                            for i in 0..num_events {
                                let result = unsafe { events.getEvent(i, event.as_mut_ptr()) };
                                crate::nice_debug_assert_eq!(result, kResultOk);

                                let event = unsafe { event.assume_init() };
                                let timing = clamp_input_event_timing(
                                    event.sampleOffset as u32,
                                    total_buffer_len as u32,
                                );

                                if event.r#type == EventTypes_::kNoteOnEvent as u16 {
                                    let event = unsafe { event.__field0.noteOn };

                                    // We need to keep track of note IDs to be able to handle not
                                    // expression value events
                                    note_expression_controller.register_note(&event);

                                    push_process_event(
                                        &mut process_events,
                                        ProcessEvent::NoteEvent(NoteEvent::NoteOn {
                                            timing,
                                            voice_id: voice_from_i32(event.noteId),
                                            channel: channel_from_i16(event.channel),
                                            key: key_from_i16(event.pitch),
                                            velocity: event.velocity,
                                        }),
                                    );
                                } else if event.r#type == EventTypes_::kNoteOffEvent as u16 {
                                    let event = unsafe { event.__field0.noteOff };

                                    push_process_event(
                                        &mut process_events,
                                        ProcessEvent::NoteEvent(NoteEvent::NoteOff {
                                            timing,
                                            voice_id: voice_from_i32(event.noteId),
                                            channel: channel_from_i16(event.channel),
                                            key: key_from_i16(event.pitch),
                                            velocity: event.velocity,
                                        }),
                                    );
                                } else if event.r#type == EventTypes_::kPolyPressureEvent as u16 {
                                    let event = unsafe { event.__field0.polyPressure };

                                    push_process_event(
                                        &mut process_events,
                                        ProcessEvent::NoteEvent(NoteEvent::PolyPressure {
                                            timing,
                                            voice_id: voice_from_i32(event.noteId),
                                            channel: channel_from_i16(event.channel),
                                            key: key_from_i16(event.pitch),
                                            pressure: event.pressure,
                                        }),
                                    );
                                } else if event.r#type == EventTypes_::kNoteExpressionValueEvent as u16 {
                                    let event = unsafe { event.__field0.noteExpressionValue };
                                    match note_expression_controller.translate_event(timing, &event) {
                                        Some(translated_event) => {
                                            push_process_event(
                                                &mut process_events,
                                                ProcessEvent::NoteEvent(translated_event),
                                            );
                                        }
                                        None => crate::nice_trace!(
                                            "Unhandled note expression type: {}",
                                            event.typeId
                                        ),
                                    }
                                } else if event.r#type == EventTypes_::kDataEvent as u16
                                    && unsafe { event.__field0.data.r#type } == 0
                                {
                                    // 0 = kMidiSysEx
                                    let event = unsafe { event.__field0.data };

                                    // `NoteEvent::from_midi` prints some tracing if parsing fails, which is
                                    // not necessarily an error
                                    assert!(!event.bytes.is_null());
                                    let sysex_buffer = unsafe {
                                        std::slice::from_raw_parts(event.bytes, event.size as usize)
                                    };
                                    // DELTON FORK DELTA: mout-2
                                    if P::RAW_SYSEX_CAPACITY != 0
                                        && sysex_buffer.first() == Some(&0xf0)
                                    {
                                        self.inner
                                            .raw_sysex
                                            .borrow_mut()
                                            .push(timing, sysex_buffer);
                                    } else if let Ok(note_event) =
                                        NoteEvent::from_midi(timing, sysex_buffer)
                                    {
                                        push_process_event(
                                            &mut process_events,
                                            ProcessEvent::NoteEvent(note_event),
                                        );
                                    };
                                }
                            }
                        }
                    }

                    // DELTON FORK DELTA: mout-2
                    self.inner.raw_sysex.borrow_mut().sort_by_timing();

                    let mut block_start = 0usize;
                    let mut block_end;
                    let mut event_start_idx = 0;
                    let result = loop {
                        // DELTON FORK DELTA: dfix-fork-2: no piece is longer than the maximum
                        let cap = block_start
                            .saturating_add(max_block_len)
                            .min(total_buffer_len);
                        // In sample-accurate automation mode we'll handle all parameter changes from the
                        // sorted process event array until we run into for the current sample, and then
                        // process the block between the current sample and the sample containing the next
                        // parameter change, if any. All timings also need to be compensated for this. As
                        // mentioned above, for this to work correctly parameter changes need to be ordered
                        // before note events at the same index.
                        // The extra scope is here to make sure we release the borrow on input_events
                        {
                            let mut input_note_events = self.inner.input_note_events.borrow_mut();
                            input_note_events.clear();

                            block_end = cap;
                            // DELTON FORK DELTA: dfix-fork-2: where the next piece starts reading,
                            // past the end unless this piece stops before an event
                            let mut next_event_idx = process_events.len();
                            for event_idx in event_start_idx..process_events.len() {
                                // DELTON FORK DELTA: dfix-fork-2: an event at or after the cut waits
                                // for its piece
                                if cap < total_buffer_len
                                    && process_events[event_idx].timing() as usize >= cap
                                {
                                    next_event_idx = event_idx;
                                    break;
                                }

                                match &process_events[event_idx] {
                                    ProcessEvent::ParameterChange {
                                        timing,
                                        hash,
                                        normalized_value,
                                    } => {
                                        // If this parameter change happens after the start of this block, then
                                        // we'll split the block here and handle this parameter change after
                                        // we've processed this block
                                        // DELTON FORK DELTA: dfix-fork-2: without sample accurate
                                        // automation the changes are here only for a cut block, and
                                        // they apply at the start of the piece they fall in
                                        if P::SAMPLE_ACCURATE_AUTOMATION
                                            && *timing != block_start as u32
                                        {
                                            next_event_idx = event_idx;
                                            block_end = *timing as usize;
                                            break;
                                        }

                                        self.inner.set_normalized_value_by_hash(
                                            *hash,
                                            *normalized_value,
                                            Some(sample_rate),
                                        );
                                    }
                                    ProcessEvent::NoteEvent(event) => {
                                        // We need to make sure to compensate the event for any block splitting,
                                        // since we had to create the event object beforehand
                                        let mut event = event.clone();
                                        event.subtract_timing(block_start as u32);

                                        permit_alloc(|| {
                                            // In the rare case the host sends a very large amount of events at once, there
                                            // is not much we can do except to just accept the allocation.
                                            if input_note_events.len() == input_note_events.capacity() {
                                                crate::nice_warn!(
                                                    "Input note event buffer filled up! This will cause \
                                                     an allocation."
                                                );
                                            }
                                            input_note_events.push_back(event);
                                        });
                                    }
                                }
                            }
                            event_start_idx = next_event_idx;
                        }

                        // DELTON FORK DELTA
                        // DELTON FORK DELTA: dfix-fork-2: a cut block needs the points of each piece
                        if P::RAW_PARAM_AUTOMATION
                            && (P::SAMPLE_ACCURATE_AUTOMATION || is_cut_block)
                            && !is_param_flush
                        {
                            self.inner
                                .raw_automation_window
                                .borrow_mut()
                                .fill_rebased_window(
                                    &self.inner.raw_automation.borrow(),
                                    block_start as u32,
                                    block_end as u32,
                                );
                        }

                        // DELTON FORK DELTA: mout-2
                        if P::RAW_SYSEX_CAPACITY != 0
                            && (P::SAMPLE_ACCURATE_AUTOMATION || is_cut_block)
                            && !is_param_flush
                        {
                            self.inner.raw_sysex_window.borrow_mut().fill_rebased_window(
                                &self.inner.raw_sysex.borrow(),
                                block_start as u32,
                                block_end as u32,
                            );
                        }

                        let result = if is_param_flush {
                            kResultOk
                        } else {
                            // After processing the events we now know where/if the block should be split,
                            // and we can start preparing audio processing
                            let block_len = block_end - block_start;

                            // The buffer manager preallocated buffer slices for all the IO and storage for
                            // any axuiliary inputs.
                            // DELTON FORK DELTA: hqk-1 (DEFECTS 488)
                            let Ok(mut buffer_manager) = self.inner.buffer_manager.try_borrow_mut() else {
                                // A `setActive(true)` on another thread is rebuilding the manager. Unlike
                                // CLAP there is no error return: a host may play whatever is in the buffer
                                // after one, and silence is the safe block.
                                crate::nice_error!(
                                    "Host tried to activate/deactivate plugin while process method is \
                                     still running"
                                );

                                if data.numSamples > 0 && !data.outputs.is_null() && data.numOutputs > 0 {
                                    for bus_idx in 0..data.numOutputs as usize {
                                        let bus = unsafe { &*data.outputs.add(bus_idx) };
                                        let channels = unsafe { bus.__field0.channelBuffers32 };
                                        if channels.is_null() {
                                            continue;
                                        }
                                        for channel_idx in 0..bus.numChannels.max(0) as usize {
                                            let samples = unsafe { *channels.add(channel_idx) };
                                            if !samples.is_null() {
                                                unsafe {
                                                    std::slice::from_raw_parts_mut(
                                                        samples,
                                                        data.numSamples as usize,
                                                    )
                                                }
                                                .fill(0.0);
                                            }
                                        }
                                    }
                                }

                                return kResultOk;
                            };
                            let buffers = unsafe {
                                buffer_manager.create_buffers(block_start, block_len, |buffer_source| {
                                    if data.numOutputs > 0
                                        && !data.outputs.is_null()
                                        && !(*data.outputs).__field0.channelBuffers32.is_null()
                                        && has_main_output
                                    {
                                        let audio_output = &*data.outputs;
                                        let ptrs =
                                            NonNull::new(audio_output.__field0.channelBuffers32).unwrap();
                                        let num_channels = audio_output.numChannels as usize;

                                        *buffer_source.main_output_channel_pointers =
                                            Some(ChannelPointers { ptrs, num_channels });
                                    }

                                    if data.numInputs > 0
                                        && !data.inputs.is_null()
                                        && !(*data.inputs).__field0.channelBuffers32.is_null()
                                        && has_main_input
                                    {
                                        let audio_input = &*data.inputs;
                                        let ptrs =
                                            NonNull::new(audio_input.__field0.channelBuffers32).unwrap();
                                        let num_channels = audio_input.numChannels as usize;

                                        *buffer_source.main_input_channel_pointers =
                                            Some(ChannelPointers { ptrs, num_channels });
                                    }

                                    if !data.inputs.is_null() {
                                        for (aux_input_no, aux_input_channel_pointers) in buffer_source
                                            .aux_input_channel_pointers
                                            .iter_mut()
                                            .enumerate()
                                        {
                                            let aux_input_idx = aux_input_no + aux_input_start_idx;
                                            // DELTON FORK DELTA: bound by `numInputs` with `>=`; it compared against `numOutputs` with `>`.
                                            if aux_input_idx >= data.numInputs as usize {
                                                break;
                                            }

                                            let audio_input = &*data.inputs.add(aux_input_idx);
                                            match NonNull::new(audio_input.__field0.channelBuffers32) {
                                                Some(ptrs) => {
                                                    let num_channels = audio_input.numChannels as usize;

                                                    *aux_input_channel_pointers =
                                                        Some(ChannelPointers { ptrs, num_channels });
                                                }
                                                None => continue,
                                            }
                                        }
                                    }

                                    if !data.outputs.is_null() {
                                        for (aux_output_no, aux_output_channel_pointers) in buffer_source
                                            .aux_output_channel_pointers
                                            .iter_mut()
                                            .enumerate()
                                        {
                                            let aux_output_idx = aux_output_no + aux_output_start_idx;
                                            // DELTON FORK DELTA: `>=`; `>` read one output bus past `numOutputs`.
                                            if aux_output_idx >= data.numOutputs as usize {
                                                break;
                                            }

                                            let audio_output = &*data.outputs.add(aux_output_idx);
                                            match NonNull::new(audio_output.__field0.channelBuffers32) {
                                                Some(ptrs) => {
                                                    let num_channels = audio_output.numChannels as usize;

                                                    *aux_output_channel_pointers =
                                                        Some(ChannelPointers { ptrs, num_channels });
                                                }
                                                None => continue,
                                            }
                                        }
                                    }
                                })
                            };

                            // We already checked whether the host has initiated a parameter flush, but in
                            // case it still did something unexpected that we did not catch we'll still try
                            // to prevent processing audio when the slices don't contain the values we
                            // expect.
                            // DELTON FORK DELTA: dfix-fork-2: no assertion for it, as a host may
                            // do so and logging allocates on the audio thread
                            let mut buffer_is_valid = true;
                            for output_buffer_slice in
                                buffers.main_buffer.as_slice_immutable().iter().chain(
                                    buffers
                                        .aux_outputs
                                        .iter()
                                        .flat_map(|buffer| buffer.as_slice_immutable().iter()),
                                )
                            {
                                if output_buffer_slice.is_empty() {
                                    buffer_is_valid = false;
                                    break;
                                }
                            }

                            // Some of the fields are left empty because VST3 does not provide this
                            // information, but the methods on [`Transport`] can reconstruct these values
                            // from the other fields
                            let mut transport = Transport::new(sample_rate);
                            if !data.processContext.is_null() {
                                let context = unsafe { &*data.processContext };

                                #[allow(clippy::unnecessary_cast)]
                                {
                                    transport.playing = context.state & kPlaying as u32 != 0;
                                    transport.recording = context.state & kRecording as u32 != 0;

                                    if context.state & kTempoValid as u32 != 0 {
                                        transport.tempo = Some(context.tempo);
                                    }

                                    if context.state & kTimeSigValid as u32 != 0 {
                                        transport.time_sig_numerator = Some(context.timeSigNumerator);
                                        transport.time_sig_denominator = Some(context.timeSigDenominator);
                                    }
                                }

                                // We need to compensate for the block splitting here
                                // DELTON FORK DELTA: dfix-fork-2: for every piece after the first,
                                // while the transport plays. A stopped one does not move.
                                let elapsed = if transport.playing { block_start } else { 0 };
                                transport.pos_samples =
                                    Some(context.projectTimeSamples + elapsed as i64);
                                #[allow(clippy::unnecessary_cast)]
                                if context.state & kProjectTimeMusicValid as u32 != 0 {
                                    if elapsed > 0 && (context.state & kTempoValid as u32 != 0) {
                                        transport.pos_beats = Some(
                                            context.projectTimeMusic
                                                + (elapsed as f64 / sample_rate as f64 / 60.0
                                                    * context.tempo),
                                        );
                                    } else {
                                        transport.pos_beats = Some(context.projectTimeMusic);
                                    }
                                }

                                #[allow(clippy::unnecessary_cast)]
                                if context.state & kBarPositionValid as u32 != 0 {
                                    // DELTON FORK DELTA: tinfo-1: a later piece moves on from
                                    // the host's bar start by whole bars
                                    let bar_start = context.barPositionMusic;
                                    let bars = if elapsed > 0 {
                                        whole_bars_since(&transport, Some(bar_start))
                                    } else {
                                        None
                                    };
                                    transport.bar_start_pos_beats = Some(
                                        bar_start
                                            + bars.map_or(0.0, |(bars, length)| bars * length),
                                    );
                                }
                                #[allow(clippy::unnecessary_cast)]
                                if context.state & kCycleActive as u32 != 0
                                    && context.state & kCycleValid as u32 != 0
                                {
                                    transport.loop_range_beats =
                                        Some((context.cycleStartMusic, context.cycleEndMusic));
                                }
                            }

                            let result = if buffer_is_valid {
                                // In the case the host misbehaves and tries to activate/deactive the plugin while the
                                // process loop is still running, just return an error.
                                if let Some(mut plugin) = self.inner.plugin.try_lock() {
                                    let mut aux = AuxiliaryBuffers {
                                        inputs: buffers.aux_inputs,
                                        outputs: buffers.aux_outputs,
                                    };

                                    let host_out_events = unsafe { ComRef::from_raw(data.outputEvents) };

                                    let mut context = self.inner.make_process_context(
                                        transport,
                                        host_out_events,
                                        total_buffer_len,
                                        block_start,
                                    );

                                    let result =
                                        plugin.process(buffers.main_buffer, &mut aux, &mut context);
                                    self.inner.last_process_status.store(result);
                                    result
                                } else {
                                    ProcessStatus::Error("Failed to acquire plugin lock")
                                }
                            } else {
                                ProcessStatus::Normal
                            };

                            match result {
                                ProcessStatus::Error(err) => {
                                    crate::nice_debug_assert_failure!("Process error: {}", err);

                                    return kResultFalse;
                                }
                                _ => kResultOk,
                            }
                        };

                        // If our block ends at the end of the buffer then that means there are no more
                        // unprocessed (parameter) events. If there are more events, we'll just keep going
                        // through this process until we've processed the entire buffer.
                        if block_end == total_buffer_len {
                            break result;
                        } else {
                            block_start = block_end;
                        }
                    };

                    // After processing audio, we'll check if the editor has sent us updated plugin state.
                    // We'll restore that here on the audio thread to prevent changing the values during the
                    // process call and also to prevent inconsistent state when the host also wants to load
                    // plugin state.
                    // No allocation: the channel's mutex was locked once when the wrapper was built.
                    let updated_state = self.inner.updated_state_receiver.try_recv();
                    if let Ok(mut state) = updated_state {
                        self.inner.set_state_inner(&mut state);

                        // We'll pass the state object back to the GUI thread so deallocation can happen
                        // there without potentially blocking the audio thread
                        if let Err(err) = self.inner.updated_state_sender.send(state) {
                            crate::nice_debug_assert_failure!(
                                "Failed to send state object back to GUI thread: {}",
                                err
                            );
                        };
                    }

                    result
                })
            },
        )
    }

    unsafe fn getTailSamples(&self) -> uint32 {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard("IAudioProcessor::getTailSamples", 0, || {
            // https://github.com/steinbergmedia/vst3_pluginterfaces/blob/2ad397ade5b51007860bedb3b01b8afd2c5f6fba/vst/ivstaudioprocessor.h#L145-L159
            match self.inner.last_process_status.load() {
                ProcessStatus::Tail(samples) => samples,
                ProcessStatus::KeepAlive => u32::MAX, // kInfiniteTail
                _ => 0,                               // kNoTail
            }
        })
    }
}

impl<P: Vst3Plugin> IMidiMappingTrait for Wrapper<P> {
    unsafe fn getMidiControllerAssignment(
        &self,
        bus_index: int32,
        channel: int16,
        midi_cc_number: CtrlNumber,
        param_id: *mut ParamID,
    ) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard(
            "IMidiMapping::getMidiControllerAssignment",
            kResultFalse,
            || {
                // DELTON FORK DELTA: hpre-3b: with the hidden MIDI bank select / program change
                // parameters, CC 0 (bank MSB), CC 32 (bank LSB) and `kCtrlProgramChange` map to the
                // channel's own parameter, so the host's program menu (the program parameter) and a MIDI
                // program change are told apart. Without them, program change maps to nothing.
                if midi_cc_number == VST3_CTRL_PROGRAM_CHANGE {
                    if !self.inner.has_midi_preset_params()
                        || bus_index != 0
                        || !(0..VST3_MIDI_CHANNELS as i16).contains(&channel)
                    {
                        return kResultFalse;
                    }

                    check_null_ptr!(param_id);
                    unsafe { *param_id = midi_preset_param_id(channel as u8, 2) };

                    return kResultOk;
                }
                if self.inner.has_midi_preset_params()
                    && (midi_cc_number == 0 || midi_cc_number == 32)
                    && bus_index == 0
                    && (0..VST3_MIDI_CHANNELS as i16).contains(&channel)
                {
                    check_null_ptr!(param_id);
                    unsafe {
                        *param_id = midi_preset_param_id(channel as u8, (midi_cc_number != 0) as u8)
                    };

                    return kResultOk;
                }

                if P::MIDI_INPUT < MidiConfig::MidiCCs
                    || bus_index != 0
                    || !(0..VST3_MIDI_CHANNELS as i16).contains(&channel)
                    || !(0..VST3_MIDI_CCS as i16).contains(&midi_cc_number)
                {
                    return kResultFalse;
                }

                check_null_ptr!(param_id);

                // We reserve a contiguous parameter range right at the end of the allowed parameter indices
                // for these MIDI CC parameters
                unsafe {
                    *param_id = VST3_MIDI_PARAMS_START
                        + midi_cc_number as u32
                        + (channel as u32 * VST3_MIDI_CCS)
                };

                kResultOk
            },
        )
    }
}

impl<P: Vst3Plugin> INoteExpressionControllerTrait for Wrapper<P> {
    unsafe fn getNoteExpressionCount(&self, bus_idx: int32, _channel: int16) -> int32 {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard(
            "INoteExpressionController::getNoteExpressionCount",
            0,
            || {
                // Apparently you need to define the predefined note expressions. Thanks VST3.
                if P::MIDI_INPUT >= MidiConfig::Basic && bus_idx == 0 {
                    note_expressions::KNOWN_NOTE_EXPRESSIONS.len() as i32
                } else {
                    0
                }
            },
        )
    }

    unsafe fn getNoteExpressionInfo(
        &self,
        bus_idx: int32,
        _channel: int16,
        note_expression_idx: int32,
        info: *mut NoteExpressionTypeInfo,
    ) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard(
            "INoteExpressionController::getNoteExpressionInfo",
            kResultFalse,
            || {
                if P::MIDI_INPUT < MidiConfig::Basic
                    || bus_idx != 0
                    || !(0..note_expressions::KNOWN_NOTE_EXPRESSIONS.len() as i32)
                        .contains(&note_expression_idx)
                {
                    return kInvalidArgument;
                }

                check_null_ptr!(info);

                unsafe { *info = mem::zeroed() };

                let info = unsafe { &mut *info };
                let note_expression_info =
                    &note_expressions::KNOWN_NOTE_EXPRESSIONS[note_expression_idx as usize];
                info.typeId = note_expression_info.type_id;
                u16strlcpy(&mut info.title, note_expression_info.title);
                u16strlcpy(&mut info.shortTitle, note_expression_info.title);
                u16strlcpy(&mut info.units, note_expression_info.unit);
                info.unitId = kNoParentUnitId;
                // This should not be needed since they're predefined, but then again you'd think you also
                // wouldn't need to define predefined note expressions now do you?
                info.valueDesc = NoteExpressionValueDescription {
                    defaultValue: 0.5,
                    minimum: 0.0,
                    maximum: 1.0,
                    stepCount: 0,
                };
                info.associatedParameterId = kNoParamId;
                info.flags = 1 << 2; // kIsAbsolute

                kResultOk
            },
        )
    }

    unsafe fn getNoteExpressionStringByValue(
        &self,
        _bus_idx: int32,
        _channel: int16,
        _id: NoteExpressionTypeID,
        _value: NoteExpressionValue,
        _string: *mut String128,
    ) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard(
            "INoteExpressionController::getNoteExpressionStringByValue",
            kResultFalse,
            || kResultFalse,
        )
    }

    unsafe fn getNoteExpressionValueByString(
        &self,
        _bus_idx: int32,
        _channel: int16,
        _id: NoteExpressionTypeID,
        _string: *const TChar,
        _value: *mut NoteExpressionValue,
    ) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard(
            "INoteExpressionController::getNoteExpressionValueByString",
            kResultFalse,
            || kResultFalse,
        )
    }
}

impl<P: Vst3Plugin> IProcessContextRequirementsTrait for Wrapper<P> {
    #[allow(clippy::unnecessary_cast)]
    unsafe fn getProcessContextRequirements(&self) -> uint32 {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard(
            "IProcessContextRequirements::getProcessContextRequirements",
            0,
            || {
                (IProcessContextRequirements_::Flags_::kNeedProjectTimeMusic
                    | IProcessContextRequirements_::Flags_::kNeedBarPositionMusic
                    | IProcessContextRequirements_::Flags_::kNeedCycleMusic
                    | IProcessContextRequirements_::Flags_::kNeedTimeSignature
                    | IProcessContextRequirements_::Flags_::kNeedTempo
                    | IProcessContextRequirements_::Flags_::kNeedTransportState)
                    as u32
            },
        )
    }
}

impl<P: Vst3Plugin> IUnitInfoTrait for Wrapper<P> {
    unsafe fn getUnitCount(&self) -> int32 {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard("IUnitInfo::getUnitCount", 0, || {
            // DELTON FORK DELTA: hpre-3: the root unit is declared only when it has the program list
            // DELTON FORK DELTA: keylab-1: which key names alone also give it
            self.inner.param_units.len() as i32 + self.num_program_lists()
        })
    }

    unsafe fn getUnitInfo(&self, unit_index: int32, info: *mut UnitInfo) -> tresult {
        check_null_ptr!(info);

        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IUnitInfo::getUnitInfo", kResultFalse, || {
                // DELTON FORK DELTA: hpre-3: with a program list the root unit comes first, carrying it
                let mut unit_index = unit_index;
                // DELTON FORK DELTA: keylab-1: a list for key names alone counts too
                if self.num_program_lists() == 1 {
                    if unit_index == 0 {
                        unsafe { *info = mem::zeroed() };
                        let info = unsafe { &mut *info };
                        info.id = kRootUnitId;
                        info.parentUnitId = kNoParentUnitId;
                        u16strlcpy(&mut info.name, "Root");
                        info.programListId = PROGRAM_LIST_ID;

                        return kResultOk;
                    }
                    unit_index -= 1;
                }

                match usize::try_from(unit_index)
                    .ok()
                    .and_then(|unit_index| self.inner.param_units.info(unit_index))
                {
                    Some((unit_id, unit_info)) => {
                        unsafe { *info = mem::zeroed() };

                        let info = unsafe { &mut *info };
                        info.id = unit_id;
                        info.parentUnitId = unit_info.parent_id;
                        u16strlcpy(&mut info.name, &unit_info.name);
                        info.programListId = kNoProgramListId;

                        kResultOk
                    }
                    None => kInvalidArgument,
                }
            })
    }

    unsafe fn getProgramListCount(&self) -> int32 {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard("IUnitInfo::getProgramListCount", 0, || {
            // DELTON FORK DELTA: hpre-3: one list, the plugin's presets, when it has any
            // DELTON FORK DELTA: keylab-1: or one program for the key names alone
            self.num_program_lists()
        })
    }

    unsafe fn getProgramListInfo(&self, list_index: int32, info: *mut ProgramListInfo) -> tresult {
        check_null_ptr!(info);

        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IUnitInfo::getProgramListInfo", kResultFalse, || {
                if list_index != 0 || !self.inner.has_program_list() {
                    return kInvalidArgument;
                }

                // DELTON FORK DELTA: keylab-1: key names and no presets: a list of one program, so the
                // pitch names have a program to belong to
                if !self.inner.has_programs() {
                    unsafe { *info = mem::zeroed() };
                    let info = unsafe { &mut *info };
                    info.id = PROGRAM_LIST_ID;
                    u16strlcpy(&mut info.name, "Programs");
                    info.programCount = 1;
                    return kResultOk;
                }

                // The host is asking for the list (it builds its program menu now), so read it again: a
                // preset file added behind the plugin's back shows here, and the host is told
                self.inner.refresh_program_list();

                unsafe { *info = mem::zeroed() };
                let info = unsafe { &mut *info };
                info.id = PROGRAM_LIST_ID;
                u16strlcpy(&mut info.name, "Presets");
                // An empty list is one program that loads nothing: a VST3 parameter cannot vanish
                info.programCount = self.inner.program_step_count() + 1;

                kResultOk
            })
    }

    unsafe fn getProgramName(
        &self,
        list_id: ProgramListID,
        program_index: int32,
        name: *mut String128,
    ) -> tresult {
        check_null_ptr!(name);

        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IUnitInfo::getProgramName", kResultFalse, || {
                // DELTON FORK DELTA: keylab-1: the one program of a list for key names alone
                if list_id == PROGRAM_LIST_ID
                    && !self.inner.has_programs()
                    && self.inner.has_program_list()
                {
                    if program_index != 0 {
                        return kInvalidArgument;
                    }
                    u16strlcpy(unsafe { &mut *name }, "Default");
                    return kResultOk;
                }

                if list_id != PROGRAM_LIST_ID
                    || !self.inner.has_programs()
                    || program_index < 0
                    || program_index > self.inner.program_step_count()
                {
                    return kInvalidArgument;
                }

                u16strlcpy(
                    unsafe { &mut *name },
                    &self.program_name(program_index as usize),
                );

                kResultOk
            })
    }

    unsafe fn getProgramInfo(
        &self,
        _list_id: ProgramListID,
        _program_index: int32,
        _attribute_id: CString,
        _attribute_value: *mut String128,
    ) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IUnitInfo::getProgramInfo", kResultFalse, || {
                kInvalidArgument
            })
    }

    // DELTON FORK DELTA: keylab-1: the plugin's key names, the same for every program
    unsafe fn hasProgramPitchNames(&self, id: ProgramListID, _index: int32) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IUnitInfo::hasProgramPitchNames", kResultFalse, || {
                if id != PROGRAM_LIST_ID {
                    return kInvalidArgument;
                }
                // The host asks this before it reads the names, so read them fresh here
                match self.inner.with_note_names(true, |names| !names.is_empty()) {
                    Some(true) => kResultOk,
                    Some(false) => kResultFalse,
                    None => kInvalidArgument,
                }
            })
    }

    // DELTON FORK DELTA: keylab-1
    unsafe fn getProgramPitchName(
        &self,
        id: ProgramListID,
        _index: int32,
        pitch: int16,
        name: *mut String128,
    ) -> tresult {
        check_null_ptr!(name);

        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IUnitInfo::getProgramPitchName", kResultFalse, || {
                if id != PROGRAM_LIST_ID {
                    return kInvalidArgument;
                }
                let Ok(key) = u8::try_from(pitch) else {
                    return kResultFalse;
                };
                match self.inner.note_name(key) {
                    Some(text) => {
                        u16strlcpy(unsafe { &mut *name }, &text);
                        kResultOk
                    }
                    None => kResultFalse,
                }
            })
    }

    unsafe fn getSelectedUnit(&self) -> UnitID {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard("IUnitInfo::getSelectedUnit", 0, || {
            // No! Steinberg! I don't want any of this! I just want to group parameters!
            kRootUnitId
        })
    }

    unsafe fn selectUnit(&self, _id: UnitID) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IUnitInfo::selectUnit", kResultFalse, || kResultFalse)
    }

    unsafe fn getUnitByBus(
        &self,
        _type_: MediaType,
        _dir: BusDirection,
        _bus_index: int32,
        _channel: int32,
        _unit_id: *mut UnitID,
    ) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IUnitInfo::getUnitByBus", kResultFalse, || {
                // Stahp it!
                kResultFalse
            })
    }

    unsafe fn setUnitProgramData(
        &self,
        _list_or_unit: int32,
        _program_idx: int32,
        _data: *mut IBStream,
    ) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner
            .guard("IUnitInfo::setUnitProgramData", kResultFalse, || {
                kInvalidArgument
            })
    }
}

impl<P: Vst3Plugin> IInfoListenerTrait for Wrapper<P> {
    unsafe fn setChannelContextInfos(&self, list: *mut IAttributeList) -> tresult {
        // DELTON FORK DELTA: hqk-2
        self.inner.guard(
            "IInfoListener::setChannelContextInfos",
            kResultFalse,
            || {
                // DELTON FORK DELTA: tinfo-1, with or without the editor
                use nice_plug_core::plugin::{PluginLocation, TrackColor};
                use vst3::Steinberg::Vst::{ChannelContext, IAttributeListTrait};

                fn track_color_from_vst3_color(color: u32) -> TrackColor {
                    TrackColor::new(
                        ((color >> 16) & 0xFF) as u8,
                        ((color >> 8) & 0xFF) as u8,
                        (color & 0xFF) as u8,
                        ((color >> 24) & 0xFF) as u8,
                    )
                }
                check_null_ptr!(list);

                let list = unsafe { ComRef::from_raw(list) };
                let Some(list) = list else {
                    return kInvalidArgument;
                };

                permit_alloc(|| {
                    // A list holds only what changed, so it is laid over what is known
                    let mut info = self.inner.current_track_info.borrow().clone();

                    let mut name_buf: String128 = [0; 128];
                    if unsafe {
                        list.getString(
                            ChannelContext::kChannelNameKey,
                            name_buf.as_mut_ptr(),
                            mem::size_of::<String128>() as u32,
                        )
                    } == kResultOk
                        && let Ok(cstr) = U16CStr::from_slice_truncate(&name_buf)
                    {
                        info = info.with_name(Some(cstr.to_string_lossy()));
                    } // Else if getting the string failed or if there is no null terminator, do nothing with the name.

                    let mut value = 0i64;
                    if unsafe { list.getInt(ChannelContext::kChannelColorKey, &mut value) }
                        == kResultOk
                    {
                        info = info.with_color(Some(track_color_from_vst3_color(value as u32)));
                    }
                    if unsafe { list.getInt(ChannelContext::kChannelIndexKey, &mut value) }
                        == kResultOk
                    {
                        info = info.with_channel_index(Some(value));
                    }
                    if unsafe { list.getInt(ChannelContext::kChannelPluginLocationKey, &mut value) }
                        == kResultOk
                    {
                        #[allow(clippy::unnecessary_cast)]
                        // The constants' type differs per platform
                        let location = {
                            use ChannelContext::ChannelPluginLocation_ as Location;
                            [
                                (Location::kPreVolumeFader as i64, PluginLocation::PreFader),
                                (Location::kPostVolumeFader as i64, PluginLocation::PostFader),
                                (Location::kUsedAsPanner as i64, PluginLocation::UsedAsPanner),
                            ]
                            .into_iter()
                            .find_map(|(code, location)| (code == value).then_some(location))
                        };
                        info = info.with_location(location);
                    }

                    self.inner.publish_track_info(info);
                });

                kResultOk
            },
        )
    }
}
