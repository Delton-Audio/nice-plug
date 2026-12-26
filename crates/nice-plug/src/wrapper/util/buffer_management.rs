//! Helpers for safely constructing [`Buffer`]s from a plugin host's audio buffers.

use std::num::NonZeroU32;
use std::ptr::NonNull;

use nice_plug_core::audio_setup::AudioIOLayout;
use nice_plug_core::buffer::Buffer;

/// Buffers created using [`create_buffers`]. At some point the main `Plugin::process()` should
/// probably also take an argument like this instead of main+aux buffers if we also want to provide
/// access to overflowing input channels for e.g. stereo to mono plugins.
pub struct Buffers<'a, 'buffer: 'a> {
    pub main_buffer: &'a mut Buffer<'buffer>,

    // We can't use `AuxiliaryBuffers` here directly because we need different lifetimes for `'a`
    // and `'buffer` while `AuxiliaryBuffers` uses the same lifetime for both.
    pub aux_inputs: &'a mut [Buffer<'buffer>],
    pub aux_outputs: &'a mut [Buffer<'buffer>],
}

/// A helper for safely creating and initializing [`Buffer`]s based on the host's input and output
/// buffers.
pub struct BufferManager {
    // DELTON FORK DELTA: dfix-fork-2
    /// The longest block the storage below holds.
    max_buffer_size: usize,

    // These are the storage backing the fields in `BufferSource`. The wrapper needs to set these
    // values to match the channel pointers provided by the host. If audio buffers are not provided
    // for a bus, then they should be set to `None`. This helper will then copy data to the buffers
    // or fill them with zeroes if there is no data, while also accounting for in-place main IO
    // buffers.
    main_input_channel_pointers: Option<ChannelPointers>,
    main_output_channel_pointers: Option<ChannelPointers>,
    aux_input_channel_pointers: Vec<Option<ChannelPointers>>,
    aux_output_channel_pointers: Vec<Option<ChannelPointers>>,

    /// The backing buffers that will be filled during `create_buffers`. This `'static` lifetime
    /// will be shortened when returning a reference to these buffers in `create_buffers` to match
    /// the function's lifetime.
    main_buffer: Buffer<'static>,

    aux_input_buffers: Vec<Buffer<'static>>,
    /// Stores the data to back `aux_input_buffers`. We need to copy the host's auxiliary input
    /// buffers to our own first because the `Buffer` API is designed around mutable buffers, and
    /// the host may reuse its input buffers between plugins.
    aux_input_storage: Vec<Vec<Vec<f32>>>,

    aux_output_buffers: Vec<Buffer<'static>>,

    // DELTON FORK DELTA: dfix-fork-1
    /// Storage for the output channels a host does not deliver, one block for each output channel
    /// of the layout. What the plugin leaves in it is thrown away.
    main_output_scratch: Vec<Vec<f32>>,
    aux_output_scratch: Vec<Vec<Vec<f32>>>,
}

// SAFETY: The raw pointers in the `ChannelPointers` fields/vectors are only used as scratch storage
//         inside of the `create_buffers()` function.
unsafe impl Send for BufferManager {}
unsafe impl Sync for BufferManager {}

/// Host data that the plugin's [`Buffer`]s should be created from. Leave these fields as `None`
/// values
#[derive(Debug)]
pub struct BufferSource<'a> {
    pub main_input_channel_pointers: &'a mut Option<ChannelPointers>,
    pub main_output_channel_pointers: &'a mut Option<ChannelPointers>,
    pub aux_input_channel_pointers: &'a mut [Option<ChannelPointers>],
    pub aux_output_channel_pointers: &'a mut [Option<ChannelPointers>],
}

/// Pointers to raw multichannel audio data for this port.
#[derive(Debug, Clone, Copy)]
pub struct ChannelPointers {
    /// A raw pointer to an array of f32 arrays, containing one array for each channel. `ptrs` must
    /// contain (at least) `num_channel` `*const f32`s, and each of those inner arrays must contain
    /// (at least) `num_samples` `f32` values.
    pub ptrs: NonNull<*mut f32>,
    /// The number of audio channels used for this port.
    pub num_channels: usize,
}

impl BufferManager {
    /// Initialize managed buffers for a specific audio IO layout. The actual buffers can be set up
    /// using channel pointer data using [`create_buffers()`][Self::create_buffers()].
    pub fn for_audio_io_layout(max_buffer_size: usize, audio_io_layout: AudioIOLayout) -> Self {
        crate::nice_debug_assert!(
            audio_io_layout
                .main_input_channels
                .map(NonZeroU32::get)
                .unwrap_or(0)
                <= audio_io_layout
                    .main_output_channels
                    .map(NonZeroU32::get)
                    .unwrap_or(0),
            "Stereo-to-mono and other many-to-few audio channel configurations are currently not \
             supported"
        );

        // The buffers are preallocated so that `create_buffers()` can be called without having to
        // allocate
        let mut main_buffer = Buffer::default();
        unsafe {
            main_buffer.set_slices(0, |output_slices| {
                output_slices.resize_with(
                    audio_io_layout
                        .main_output_channels
                        .map(NonZeroU32::get)
                        .unwrap_or(0) as usize,
                    || &mut [],
                );
            })
        };

        let mut aux_input_buffers = Vec::with_capacity(audio_io_layout.aux_input_ports.len());
        let mut aux_input_storage = Vec::with_capacity(audio_io_layout.aux_input_ports.len());
        for num_channels in audio_io_layout.aux_input_ports {
            let mut buffer = Buffer::default();
            unsafe {
                buffer.set_slices(0, |slices| {
                    slices.resize_with(num_channels.get() as usize, || &mut []);
                })
            };

            aux_input_buffers.push(buffer);
            aux_input_storage.push(vec![
                vec![0.0; max_buffer_size];
                num_channels.get() as usize
            ]);
        }

        let mut aux_output_buffers = Vec::with_capacity(audio_io_layout.aux_output_ports.len());
        for num_channels in audio_io_layout.aux_output_ports {
            let mut buffer = Buffer::default();
            unsafe {
                buffer.set_slices(0, |slices| {
                    slices.resize_with(num_channels.get() as usize, || &mut []);
                })
            };

            aux_output_buffers.push(buffer);
        }

        Self {
            // DELTON FORK DELTA: dfix-fork-2
            max_buffer_size,

            main_input_channel_pointers: None,
            main_output_channel_pointers: None,
            aux_input_channel_pointers: vec![None; audio_io_layout.aux_input_ports.len()],
            aux_output_channel_pointers: vec![None; audio_io_layout.aux_output_ports.len()],

            main_buffer,

            aux_input_buffers,
            aux_input_storage,

            aux_output_buffers,

            // DELTON FORK DELTA: dfix-fork-1: allocated here, never in `create_buffers()`
            main_output_scratch: vec![
                vec![0.0; max_buffer_size];
                audio_io_layout
                    .main_output_channels
                    .map(NonZeroU32::get)
                    .unwrap_or(0) as usize
            ],
            aux_output_scratch: audio_io_layout
                .aux_output_ports
                .iter()
                .map(|num_channels| vec![vec![0.0; max_buffer_size]; num_channels.get() as usize])
                .collect(),
        }
    }

    /// Initialize the buffers using the host provided buffer pointers and return a reference to the
    /// created buffers that can be passed to `Plugin::process()`. This accounts for in-place main
    /// IO, missing channel pointers, null pointers, and mismatching channel counts. All
    /// uninitialized buffer data (aux outputs, and main output channels with no matching input
    /// channel) are filled with zeroes.
    ///
    /// `sample_offset` and `num_samples` can be used to slice a set of host channel pointers for
    /// sample accurate automation.
    ///
    // DELTON FORK DELTA: dfix-fork-1
    /// Where the host delivers at least one main output channel, every other output channel it did
    /// not deliver (main or auxiliary) gets storage of its own, which starts the block like a
    /// delivered one: a main channel with its input copied in, anything else with silence. Where it
    /// delivers no main output channel, the missing outputs are empty slices, and the caller skips
    /// processing.
    ///
    // DELTON FORK DELTA: dfix-fork-2
    /// `num_samples` is at most the `max_buffer_size` this was made with: the wrappers cut a longer
    /// block into pieces. For a longer one all buffers are empty.
    ///
    /// # Panics
    ///
    /// May panic if one of the inner channel pointers is a null pointer.
    ///
    /// # Safety
    ///
    /// Any provided `ChannelPointers` must point to memory regions that remain valid to read from
    /// or write to for the lifetime of the returned [`Buffers`].
    pub unsafe fn create_buffers<'a, 'buffer: 'a>(
        &'a mut self,
        sample_offset: usize,
        num_samples: usize,
        set_buffer_sources: impl FnOnce(&mut BufferSource),
    ) -> Buffers<'a, 'buffer> {
        // Make sure the caller can't forget to unset previously set values
        self.main_input_channel_pointers = None;
        self.main_output_channel_pointers = None;
        self.aux_input_channel_pointers.fill(None);
        self.aux_output_channel_pointers.fill(None);
        set_buffer_sources(&mut BufferSource {
            main_input_channel_pointers: &mut self.main_input_channel_pointers,
            main_output_channel_pointers: &mut self.main_output_channel_pointers,
            aux_input_channel_pointers: &mut self.aux_input_channel_pointers,
            aux_output_channel_pointers: &mut self.aux_output_channel_pointers,
        });

        // DELTON FORK DELTA: dfix-fork-2: cannot happen, as the wrappers cut the host's block. The
        // storage never grows on the audio thread, and logging would allocate there too.
        if num_samples > self.max_buffer_size {
            return unsafe { self.empty_buffers() };
        }

        // DELTON FORK DELTA: dfix-fork-1
        let has_main_output = self
            .main_output_channel_pointers
            .is_some_and(|pointers| pointers.num_channels > 0);

        // The main buffer points directly to the main output pointers
        unsafe {
            self.main_buffer.set_slices(num_samples, |output_slices| {
                match self.main_output_channel_pointers {
                    Some(output_channel_pointers) => {
                        // DELTON FORK DELTA: hqk-1: the layout-versus-host channel count assertion
                        // that stood here is gone. A host passing fewer (or more) channels than the
                        // layout is handled by the capped loop and the dangling-slice cleanup below,
                        // and the assertion panicked under `cfg(test)` before that handling ran.
                        for (channel_idx, output_slice) in output_slices
                            .iter_mut()
                            .enumerate()
                            .take(output_channel_pointers.num_channels)
                        {
                            let output_channel_pointer =
                                output_channel_pointers.ptrs.as_ptr().add(channel_idx);

                            *output_slice = std::slice::from_raw_parts_mut(
                                (*output_channel_pointer).add(sample_offset),
                                num_samples,
                            );
                        }

                        // If the caller/host should have provided buffer pointers but didn't then we
                        // must get rid of any dangling slices. DELTON FORK DELTA: capped at the
                        // slots that exist; a host passing more channels than the layout (or any
                        // channels before activation, when there are no slots) must not panic.
                        let first_unused = output_channel_pointers
                            .num_channels
                            .min(output_slices.len());

                        // DELTON FORK DELTA: dfix-fork-1: the channels the host did not deliver.
                        // Filled before the input is copied into the delivered ones below, so a
                        // host's aliasing cannot overwrite it first.
                        for (channel_idx, (output_slice, storage)) in output_slices
                            .iter_mut()
                            .zip(self.main_output_scratch.iter_mut())
                            .enumerate()
                            .skip(first_unused)
                        {
                            if !has_main_output {
                                *output_slice = &mut [];
                                continue;
                            }

                            let input = self
                                .main_input_channel_pointers
                                .filter(|pointers| channel_idx < pointers.num_channels)
                                .map(|pointers| {
                                    let pointer = *pointers.ptrs.as_ptr().add(channel_idx);
                                    std::slice::from_raw_parts(
                                        pointer.add(sample_offset),
                                        num_samples,
                                    )
                                });
                            *output_slice = scratch_channel(storage, num_samples, input);
                        }
                    }
                    // DELTON FORK DELTA: dfix-fork-1: no assertion that the layout has no main
                    // output: a host may deliver none (and logging allocates on the audio thread)
                    None => output_slices.fill_with(|| &mut []),
                }
            });
        }

        // Since nice-plug processes audio in-place, main input data needs to be copied to the main
        // output buffers
        if let (Some(input_channel_pointers), Some(output_channel_pointers)) = (
            self.main_input_channel_pointers,
            self.main_output_channel_pointers,
        ) {
            unsafe {
                self.main_buffer.set_slices(num_samples, |output_slices| {
                    // DELTON FORK DELTA: hqk-1 (DEFECTS 491): bounded by both host channel counts,
                    // so a host passing more input than output channels never reads past the end
                    // of the output pointer array.
                    for (channel_idx, output_slice) in output_slices.iter_mut().enumerate().take(
                        input_channel_pointers
                            .num_channels
                            .min(output_channel_pointers.num_channels),
                    ) {
                        let input_channel_pointer =
                            *input_channel_pointers.ptrs.as_ptr().add(channel_idx);
                        let output_channel_pointer =
                            *output_channel_pointers.ptrs.as_ptr().add(channel_idx);

                        // If the host processes the main IO out of place then the inputs need to be
                        // copied to the output buffers. Otherwise the input should already be there.
                        if input_channel_pointer != output_channel_pointer {
                            output_slice.copy_from_slice(std::slice::from_raw_parts_mut(
                                input_channel_pointer.add(sample_offset),
                                num_samples,
                            ))
                        }
                    }
                });
            }

            // Any excess channels will need to be filled with zeroes since they'd otherwise point
            // to whatever was left in the buffer
            if input_channel_pointers.num_channels < output_channel_pointers.num_channels {
                unsafe {
                    self.main_buffer.set_slices(num_samples, |output_slices| {
                        // DELTON FORK DELTA: dfix-fork-1: capped at the slots that exist
                        let first_silent =
                            input_channel_pointers.num_channels.min(output_slices.len());
                        for slice in &mut output_slices[first_silent..] {
                            slice.fill(0.0);
                        }
                    });
                }
            }
        }

        // Because nice-plug's `Buffer` type is geared around in-place processing, auxiliary inputs
        // need to be copied to our own buffers first (backed by the 'storage' vectors on this
        // object). That way the plugin can modify those buffers like any other buffers.
        for (input_channel_pointers, (input_storage, input_buffer)) in
            self.aux_input_channel_pointers.iter().zip(
                self.aux_input_storage
                    .iter_mut()
                    .zip(self.aux_input_buffers.iter_mut()),
            )
        {
            // Since these buffers are backed by our own storage, we can fill them with zeroes if
            // the pointers are missing for whatever reason that might be. DELTON FORK DELTA: a
            // missing port is legal (an unconnected sidechain, or a VST3 host that deactivated the
            // bus), so it is no longer a debug assertion: that logged, and logging allocates on
            // the audio thread.
            if let Some(input_channel_pointers) = input_channel_pointers {
                crate::nice_debug_assert_eq!(
                    input_channel_pointers.num_channels,
                    input_storage.len()
                );
            }
            unsafe {
                input_buffer.set_slices(num_samples, |input_slices| {
                    // Since we initialized both `input_buffer` and `input_storage` this invariant
                    // should never fail unless we made an error ourselves
                    debug_assert_eq!(input_slices.len(), input_storage.len());

                    for (channel_idx, (channel_slice, channel_storage)) in input_slices
                        .iter_mut()
                        .zip(input_storage.iter_mut())
                        .enumerate()
                    {
                        // The host's samples for this channel. A channel the host did not provide
                        // (no pointers, or fewer channels than the port declares) reads as zeroes.
                        let host_channel = input_channel_pointers
                            .as_ref()
                            .filter(|pointers| channel_idx < pointers.num_channels)
                            .map(|pointers| {
                                let pointer = *pointers.ptrs.as_ptr().add(channel_idx);
                                std::slice::from_raw_parts_mut(
                                    pointer.add(sample_offset),
                                    num_samples,
                                )
                            });

                        // DELTON FORK DELTA: never allocate on the audio thread: `resize` stays
                        // within the capacity reserved for `max_buffer_size`
                        channel_storage.resize(num_samples, 0.0);
                        match host_channel {
                            Some(host_channel) => channel_storage.copy_from_slice(host_channel),
                            None => channel_storage.fill(0.0),
                        }
                        // SAFETY: `channel_storage` is no longer used accessed directly after this
                        *channel_slice = &mut *(channel_storage.as_mut_slice() as *mut [f32]);
                    }
                });
            }
        }

        // The auxiliary output buffers can point directly to the host's buffers. This logic is the
        // same as the main outputs, minus the copying of input cdata
        for (output_channel_pointers, (output_scratch, output_buffer)) in
            self.aux_output_channel_pointers.iter().zip(
                self.aux_output_scratch
                    .iter_mut()
                    .zip(self.aux_output_buffers.iter_mut()),
            )
        {
            unsafe {
                output_buffer.set_slices(num_samples, |output_slices| {
                    // DELTON FORK DELTA: dfix-fork-1: a host may deliver fewer channels than the
                    // port has, or none, so neither is asserted against
                    let delivered = output_channel_pointers
                        .map_or(0, |pointers| pointers.num_channels.min(output_slices.len()));

                    if let Some(output_channel_pointers) = output_channel_pointers {
                        for (channel_idx, output_slice) in
                            output_slices.iter_mut().enumerate().take(delivered)
                        {
                            let output_channel_pointer =
                                output_channel_pointers.ptrs.as_ptr().add(channel_idx);

                            *output_slice = std::slice::from_raw_parts_mut(
                                (*output_channel_pointer).add(sample_offset),
                                num_samples,
                            );

                            // The host may not zero out the buffers, and assume the plugin always
                            // write something there
                            output_slice.fill(0.0);
                        }
                    }

                    // The channels the host did not deliver: scratch storage when the block is
                    // processed, else no dangling slices.
                    for (output_slice, storage) in output_slices
                        .iter_mut()
                        .zip(output_scratch.iter_mut())
                        .skip(delivered)
                    {
                        *output_slice = if has_main_output {
                            scratch_channel(storage, num_samples, None)
                        } else {
                            &mut []
                        };
                    }
                });
            }
        }

        unsafe { self.buffers() }
    }

    // DELTON FORK DELTA: dfix-fork-2
    /// Buffers of zero samples, without a dangling slice.
    ///
    /// # Safety
    ///
    /// As [`Self::buffers`].
    unsafe fn empty_buffers<'a, 'buffer: 'a>(&'a mut self) -> Buffers<'a, 'buffer> {
        for buffer in std::iter::once(&mut self.main_buffer)
            .chain(self.aux_input_buffers.iter_mut())
            .chain(self.aux_output_buffers.iter_mut())
        {
            unsafe { buffer.set_slices(0, |slices| slices.fill_with(|| &mut [])) };
        }

        unsafe { self.buffers() }
    }

    /// The buffers as they are set up.
    ///
    /// # Safety
    ///
    /// Every slice in them must point to memory that stays valid for `'a`.
    unsafe fn buffers<'a, 'buffer: 'a>(&'a mut self) -> Buffers<'a, 'buffer> {
        // SAFETY: The 'static lifetimes on the objects are needed so we can store the buffers.
        //         Their actual lifetimes are `'a`, so we need to shrink them here. The contents are
        //         valid for as long as the returned object is borrowed.
        unsafe {
            std::mem::transmute::<Buffers<'a, 'static>, Buffers<'a, 'buffer>>(Buffers {
                main_buffer: &mut self.main_buffer,
                aux_inputs: &mut self.aux_input_buffers,
                aux_outputs: &mut self.aux_output_buffers,
            })
        }
    }
}

// DELTON FORK DELTA: dfix-fork-1
/// `num_samples` of `storage` for a channel the host did not deliver, holding `input` or silence.
/// `num_samples` must be within the capacity the storage was made with.
///
/// # Safety
///
/// The storage must not be touched again while the slice is in use.
unsafe fn scratch_channel<'a>(
    storage: &mut Vec<f32>,
    num_samples: usize,
    input: Option<&[f32]>,
) -> &'a mut [f32] {
    storage.resize(num_samples, 0.0);
    match input {
        Some(input) => storage.copy_from_slice(input),
        None => storage.fill(0.0),
    }
    unsafe { &mut *(storage.as_mut_slice() as *mut [f32]) }
}

#[cfg(any(miri, test))]
mod miri {
    use nice_plug_core::audio_setup::{PortNames, new_nonzero_u32};

    use super::*;

    const BUFFER_SIZE: usize = 512;
    const NUM_MAIN_INPUT_CHANNELS: usize = 1;
    const NUM_MAIN_OUTPUT_CHANNELS: usize = 2;

    const NUM_AUX_CHANNELS: usize = 2;
    const NUM_AUX_PORTS: usize = 2;

    const AUDIO_IO_LAYOUT: AudioIOLayout = AudioIOLayout {
        main_input_channels: Some(new_nonzero_u32(NUM_MAIN_INPUT_CHANNELS as u32)),
        main_output_channels: Some(new_nonzero_u32(NUM_MAIN_OUTPUT_CHANNELS as u32)),
        aux_input_ports: &[new_nonzero_u32(NUM_AUX_CHANNELS as u32); NUM_AUX_PORTS],
        aux_output_ports: &[new_nonzero_u32(NUM_AUX_CHANNELS as u32); NUM_AUX_PORTS],
        names: PortNames::const_default(),
    };

    #[test]
    fn buffer_io() {
        // This works very similarly to the standalone CPAL and dummy backends
        let mut main_io_storage = vec![vec![0.0f32; BUFFER_SIZE]; NUM_MAIN_OUTPUT_CHANNELS];
        let mut aux_input_storage =
            vec![vec![vec![0.0f32; BUFFER_SIZE]; NUM_AUX_CHANNELS]; NUM_AUX_PORTS];
        let mut aux_output_storage =
            vec![vec![vec![0.0f32; BUFFER_SIZE]; NUM_AUX_CHANNELS]; NUM_AUX_PORTS];

        let mut main_io_channel_pointers: Vec<*mut f32> = main_io_storage
            .iter_mut()
            .map(|channel_slice| channel_slice.as_mut_ptr())
            .collect();
        let mut aux_input_channel_pointers: Vec<Vec<*mut f32>> = aux_input_storage
            .iter_mut()
            .map(|aux_input_storage| {
                aux_input_storage
                    .iter_mut()
                    .map(|channel_slice| channel_slice.as_mut_ptr())
                    .collect()
            })
            .collect();
        let mut aux_output_channel_pointers: Vec<Vec<*mut f32>> = aux_output_storage
            .iter_mut()
            .map(|aux_output_storage| {
                aux_output_storage
                    .iter_mut()
                    .map(|channel_slice| channel_slice.as_mut_ptr())
                    .collect()
            })
            .collect();

        // The actual buffer management here works the same as in the JACK backend. See that
        // implementation for more information.
        let mut buffer_manager = BufferManager::for_audio_io_layout(BUFFER_SIZE, AUDIO_IO_LAYOUT);
        let buffers = unsafe {
            buffer_manager.create_buffers(0, BUFFER_SIZE, |buffer_sources| {
                *buffer_sources.main_output_channel_pointers = Some(ChannelPointers {
                    ptrs: NonNull::new(main_io_channel_pointers.as_mut_ptr()).unwrap(),
                    num_channels: main_io_channel_pointers.len(),
                });
                *buffer_sources.main_input_channel_pointers = Some(ChannelPointers {
                    ptrs: NonNull::new(main_io_channel_pointers.as_mut_ptr()).unwrap(),
                    num_channels: NUM_MAIN_INPUT_CHANNELS.min(main_io_channel_pointers.len()),
                });

                for (input_source_channel_pointers, input_channel_pointers) in buffer_sources
                    .aux_input_channel_pointers
                    .iter_mut()
                    .zip(aux_input_channel_pointers.iter_mut())
                {
                    *input_source_channel_pointers = Some(ChannelPointers {
                        ptrs: NonNull::new(input_channel_pointers.as_mut_ptr()).unwrap(),
                        num_channels: input_channel_pointers.len(),
                    });
                }

                for (output_source_channel_pointers, output_channel_pointers) in buffer_sources
                    .aux_output_channel_pointers
                    .iter_mut()
                    .zip(aux_output_channel_pointers.iter_mut())
                {
                    *output_source_channel_pointers = Some(ChannelPointers {
                        ptrs: NonNull::new(output_channel_pointers.as_mut_ptr()).unwrap(),
                        num_channels: output_channel_pointers.len(),
                    });
                }
            })
        };

        for channel_samples in buffers
            .main_buffer
            .iter_samples()
            .chain(
                buffers
                    .aux_inputs
                    .iter_mut()
                    .flat_map(|buffer| buffer.iter_samples()),
            )
            .chain(
                buffers
                    .aux_outputs
                    .iter_mut()
                    .flat_map(|buffer| buffer.iter_samples()),
            )
        {
            for sample in channel_samples {
                *sample += 1.0;
            }
        }

        // These checks are fine due to stacked borrows even without explicitly dropping `buffers`.
        // If we were to access `buffers` again after this miri would trigger an error.
        for channel in main_io_storage
            .iter()
            .chain(aux_output_storage.iter().flat_map(|storage| storage.iter()))
        {
            for sample in channel {
                assert!(*sample == 1.0);
            }
        }

        for channel in aux_input_storage.iter().flat_map(|storage| storage.iter()) {
            for sample in channel {
                assert!(*sample == 0.0);
            }
        }
    }

    #[test]
    fn wider_main_input_than_output_copies_only_the_shared_channels() {
        const SAMPLES: usize = 8;
        const LAYOUT: AudioIOLayout = AudioIOLayout {
            main_input_channels: Some(new_nonzero_u32(2)),
            main_output_channels: Some(new_nonzero_u32(2)),
            aux_input_ports: &[],
            aux_output_ports: &[],
            names: PortNames::const_default(),
        };

        // Out of place, and the host passes two input channels but only one output channel
        let mut input_storage: Vec<Vec<f32>> = vec![
            (1..=SAMPLES).map(|i| i as f32).collect(),
            (1..=SAMPLES).map(|i| -(i as f32)).collect(),
        ];
        let mut output_storage = [vec![0.0f32; SAMPLES]];
        let mut input_pointers: Vec<*mut f32> = input_storage
            .iter_mut()
            .map(|channel| channel.as_mut_ptr())
            .collect();
        let mut output_pointers: Vec<*mut f32> = output_storage
            .iter_mut()
            .map(|channel| channel.as_mut_ptr())
            .collect();

        let mut buffer_manager = BufferManager::for_audio_io_layout(SAMPLES, LAYOUT);
        let buffers = unsafe {
            buffer_manager.create_buffers(0, SAMPLES, |buffer_sources| {
                *buffer_sources.main_input_channel_pointers = Some(ChannelPointers {
                    ptrs: NonNull::new(input_pointers.as_mut_ptr()).unwrap(),
                    num_channels: input_pointers.len(),
                });
                *buffer_sources.main_output_channel_pointers = Some(ChannelPointers {
                    ptrs: NonNull::new(output_pointers.as_mut_ptr()).unwrap(),
                    num_channels: output_pointers.len(),
                });
            })
        };

        let main = buffers.main_buffer.as_slice_immutable();
        assert_eq!(main[0], [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
        // DELTON FORK DELTA: dfix-fork-1: the channel the host did not deliver has scratch storage,
        // with the input copied into it as into a delivered one
        assert_eq!(main[1], [-1.0, -2.0, -3.0, -4.0, -5.0, -6.0, -7.0, -8.0]);
        assert_eq!(output_storage[0], [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    }

    // DELTON FORK DELTA: dfix-fork-1
    #[test]
    fn channels_the_host_did_not_deliver_get_their_own_scratch_storage() {
        const SAMPLES: usize = 8;
        const LAYOUT: AudioIOLayout = AudioIOLayout {
            main_input_channels: Some(new_nonzero_u32(1)),
            main_output_channels: Some(new_nonzero_u32(3)),
            aux_input_ports: &[],
            aux_output_ports: &[new_nonzero_u32(2)],
            names: PortNames::const_default(),
        };

        let mut input_storage = [vec![1.0f32; SAMPLES]];
        let mut output_storage = [vec![9.0f32; SAMPLES]];
        let mut aux_storage = [vec![9.0f32; SAMPLES]];
        let mut input_pointers = [input_storage[0].as_mut_ptr()];
        let mut output_pointers = [output_storage[0].as_mut_ptr()];
        let mut aux_pointers = [aux_storage[0].as_mut_ptr()];
        let input = ChannelPointers {
            ptrs: NonNull::new(input_pointers.as_mut_ptr()).unwrap(),
            num_channels: 1,
        };
        let output = ChannelPointers {
            ptrs: NonNull::new(output_pointers.as_mut_ptr()).unwrap(),
            num_channels: 1,
        };
        let aux = ChannelPointers {
            ptrs: NonNull::new(aux_pointers.as_mut_ptr()).unwrap(),
            num_channels: 1,
        };

        let mut buffer_manager = BufferManager::for_audio_io_layout(SAMPLES, LAYOUT);
        // Twice: what the plugin left in the scratch storage is gone at the next block
        for _ in 0..2 {
            let buffers = unsafe {
                buffer_manager.create_buffers(0, SAMPLES, |sources| {
                    *sources.main_input_channel_pointers = Some(input);
                    *sources.main_output_channel_pointers = Some(output);
                    sources.aux_output_channel_pointers[0] = Some(aux);
                })
            };
            let main = buffers.main_buffer.as_slice_immutable();
            assert_eq!(main[0], [1.0; SAMPLES]);
            assert_eq!(main[1], [0.0; SAMPLES]);
            assert_eq!(main[2], [0.0; SAMPLES]);
            let aux_slices = buffers.aux_outputs[0].as_slice_immutable();
            assert_eq!(aux_slices[0], [0.0; SAMPLES]);
            assert_eq!(aux_slices[1], [0.0; SAMPLES]);
            let mut starts: Vec<*const f32> = main
                .iter()
                .chain(aux_slices.iter())
                .map(|channel| channel.as_ptr())
                .collect();
            starts.sort();
            starts.dedup();
            assert_eq!(starts.len(), 5, "no two channels share storage");
            for channel in buffers.main_buffer.as_slice() {
                channel.fill(5.0);
            }
            for channel in buffers.aux_outputs[0].as_slice() {
                channel.fill(5.0);
            }
        }
    }

    // DELTON FORK DELTA: dfix-fork-1
    #[test]
    fn without_a_delivered_main_output_the_block_is_left_to_be_skipped() {
        const SAMPLES: usize = 8;
        const LAYOUT: AudioIOLayout = AudioIOLayout {
            main_input_channels: None,
            main_output_channels: Some(new_nonzero_u32(2)),
            aux_input_ports: &[],
            aux_output_ports: &[new_nonzero_u32(1)],
            names: PortNames::const_default(),
        };

        let mut aux_storage = [vec![9.0f32; SAMPLES]];
        let mut aux_pointers = [aux_storage[0].as_mut_ptr()];
        let aux = ChannelPointers {
            ptrs: NonNull::new(aux_pointers.as_mut_ptr()).unwrap(),
            num_channels: 1,
        };
        let mut buffer_manager = BufferManager::for_audio_io_layout(SAMPLES, LAYOUT);
        let buffers = unsafe {
            buffer_manager.create_buffers(0, SAMPLES, |sources| {
                sources.aux_output_channel_pointers[0] = Some(aux);
            })
        };
        assert!(
            buffers
                .main_buffer
                .as_slice_immutable()
                .iter()
                .all(|channel| channel.is_empty())
        );
        assert_eq!(
            aux_storage[0], [0.0; SAMPLES],
            "a delivered aux is silenced"
        );
    }
}
