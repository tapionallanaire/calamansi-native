// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-logging-diagnostics`: the test switches of a profiling build.
//!
//! `adb shell setprop debug.azahar.experiment <sum of values>`, and `debug.azahar.experiment2` to `6`; or a line of
//! `diag.txt` (see [`diagnostics`](super::diagnostics)). Read again twice a second while a game runs. All are off in
//! any other build. The documentation names what each one switches in the C++; a gap in the bits is a switch that was
//! taken out there.

use super::trace_markers;

macro_rules! experiments {
    ($($(#[$doc:meta])* $name:ident = $word:literal, $bits:literal;)*) => {
        /// A behaviour that can be switched while a game runs, to measure its effect or to find a fault.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Experiment { $($(#[$doc])* $name,)* }

        impl Experiment {
            pub const ALL: &[(&str, Self)] = &[$((stringify!($name), Self::$name),)*];

            /// Which property it is in, from 1, and its bits there.
            pub const fn place(self) -> (usize, u32) {
                match self { $(Self::$name => ($word, $bits),)* }
            }
        }
    };
}

impl Experiment {
    #[inline]
    pub fn on(self) -> bool {
        self.bits() != 0
    }

    /// Its bits of the property, in place. Only `TranslationWithout` has more than one.
    #[inline]
    pub fn bits(self) -> u32 {
        let (word, bits) = self.place();
        trace_markers::experiment_word(word) & bits
    }

    pub fn by_name(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(known, _)| *known == name).map(|(_, experiment)| *experiment)
    }
}

experiments! {
    /// Drop unlit draws that test depth without writing it (glows,
    /// particles and other blended effects)
    SkipEffectDraws = 1, 0x2;
    /// Drop draws that use fragment lighting
    SkipLitDraws = 1, 0x4;
    /// Drop unlit draws without depth test (2D overlays)
    SkipFlatDraws = 1, 0x8;
    /// Save shaders generated from now on next to the frame dumps
    DumpShaders = 1, 0x10;
    /// Drop unlit draws that test and write depth
    SkipUnlitSolidDraws = 1, 0x20;
    /// Vertex shaders test bool uniforms at run time, as before
    GenericVertexShaders = 1, 0x100;
    /// Log every image the display reports, for the hitch tracker
    LogPresents = 1, 0x2000;
    /// Do not ask the display for a time for each image
    NoPresentTimes = 1, 0x10000;
    /// Do not keep emulated VBlanks in step with the display
    NoDisplayRateLock = 1, 0x20000;
    /// Do not keep recompiled code for reuse. Read when a title
    /// starts or a save state is loaded.
    NoJitCodeCache = 1, 0x40000;
    /// Hold the emulation up for 30 ms once a second, to see how
    /// what depends on its pace copes with frames that come late
    InjectHitches = 1, 0x200000;
    /// As the "Enable Realtime Audio" setting: sound is produced in
    /// step with real time, however slowly the game runs
    RealtimeAudio = 1, 0x400000;
    /// Vulkan: all the arithmetic of fragment shaders is marked as needing no more than half
    /// precision, to measure what that is worth. Renders incorrectly.
    RelaxedShaderPrecision = 1, 0x8000000;
    /// Fragment shaders leave out fragment lighting and use a fixed colour in its place, to
    /// measure what the lighting of a lit fragment costs. Renders incorrectly.
    SkipLightingMath = 1, 0x10000000;
    /// When the emulation is late with the sound, the device goes without until it comes, as
    /// before: no frames are mixed ahead of it
    NoAudioAhead = 2, 0x8;
    /// Vulkan: a pipeline is built in one piece, its shader stages compiled together, as
    /// before, also where the driver can build the stages one by one and keep each. Read
    /// when a pipeline is first asked for.
    MonolithicPipelines = 2, 0x20;
    /// Vulkan: a pipeline put together from separately built stages is built again in one
    /// piece in the background and that one drawn with from then on, and a pipeline the
    /// driver's cache holds in one piece is taken from there, as before. Read when a pipeline
    /// is built.
    RebuildPipelinesInOnePiece = 2, 0x80;
    /// A title that asks for the New 3DS's 804 MHz processor clock gets all of that emulated
    /// CPU time whether the host can deliver it in real time or not, as before
    FixedProcessorClock = 2, 0x200;
    /// With the decoder thread: the game gets the interrupt that says a command is done when
    /// the host is done with it, not when it hands the command over. As it is otherwise, the
    /// game is told at hand-over, with the delay the command at that place of its frame took
    /// the frame before, and the decoding goes on behind it: a game that waits for "done"
    /// before it goes on works on its next frame while the last is decoded. The bytes of a
    /// command list are copied at hand-over, and what the decoder reads or writes cannot be
    /// touched without waiting for it, or is copied as well where the game keeps writing it
    /// (Memory::MemorySystem::ArmGpuReferences). Read when the emulated GPU is set up.
    LateGpuCompletion = 2, 0x80000000;
    /// For measuring. Every command list, sent or called from one, is compared with what
    /// was at its address the time before, and every read and write the game makes on a
    /// cached page is looked up in the cache, for the lines "command lists", "lists called
    /// from them" and "of those" of the hitch summary. Costs a few percent of the emulation
    /// thread.
    MeasureCommandLists = 2, 0x4000000;
    /// For measuring. Vulkan: counts how much of the vertex and index data of its draws
    /// the game writes anew from frame to frame, and how much of it before the host GPU has
    /// drawn with it, which is what a draw that takes it in place would get wrong
    /// (Vulkan::GuestDataWatch). A line in the log every ten seconds.
    MeasureVertexData = 2, 0x100000;
    /// Vulkan, with multisampling: the fragment shader runs once a pixel, not once a
    /// sample. Read when a pipeline is built.
    NoSampleShading = 2, 0x8000;
    /// For measuring, the picture may be wrong. Vulkan: no render pass loads what its
    /// attachments hold, which tells what the loads cost a GPU that renders in tiles
    NoAttachmentLoads = 2, 0x800;
    /// For measuring, the picture may be wrong. Vulkan: no render pass stores depth and
    /// stencil
    NoDepthStores = 2, 0x1000;
    /// A game that draws its scene twice, a part of a pixel apart, and blends the two images
    /// (its own anti-aliasing) has both passes drawn. See VideoCore::TwinPassRule.
    KeepSecondScenePass = 3, 0x1;
    /// For finding out why a scene drawn twice is not taken for one: the first draw of a
    /// second pass that is not like its counterpart in the first is described in the log
    /// (a dozen times).
    ExplainScenePasses = 3, 0x2;
    /// For seeing that the game does not wait for its storage: every write of the recompiled
    /// code that is kept (Core::JitCodeCache) is held for five seconds first, as a storage
    /// that stalls would.
    SlowCodeStorage = 3, 0x10;
    /// The depth buffer is made ready with what its memory holds, as before, also for a draw
    /// that overwrites depth and stencil in all of its viewport: read back from the GPU where
    /// another surface has the newest bytes (RasterizerCache::ValidateSurface).
    LoadOverwrittenDepth = 3, 0x20;
    /// A title is never given less than the Old 3DS's processor clock, as before, also where
    /// the host cannot run it in real time at that (Core::Timing::GovernProcessorClock).
    ConsoleClockFloor = 3, 0x40;
    /// Vulkan: every draw copies its vertex and index data, as LegacyVertexCopies, but looked
    /// at with every draw, so that it can be turned on and off while a game runs
    /// (RasterizerVulkan::MayReadInPlace).
    CopiedVertexData = 3, 0x80;
    /// Vulkan: a draw of a few vertices counts as writing all of the rectangle it is confined
    /// to, as before, not just the box around its triangles, so that the second image of its
    /// target is brought up to date in all of that rectangle (RasterizerVulkan::WrittenBy).
    WholeAreaWritten = 3, 0x100;
    /// For seeing whether the model of the console's GPU is what sets a game's frame rate
    /// (Pica::DelayGenerator): the time it lets pass before a command list is reported done
    /// is a quarter of what it is otherwise.
    FasterConsoleGpu = 3, 0x200;
    /// The second of two runs of draws that make the same image of the top screen, one for
    /// each eye, is drawn as before (Pica::PicaCore::RepeatedPass). ExplainScenePasses also
    /// has more lines written on why a second run was no repetition.
    KeepRepeatedPass = 3, 0x400;
    /// For seeing that neither the game nor the system log waits for the storage the log
    /// file is on: every write of the file is held up as a storage that lets 12 KiB a second
    /// through would hold it (Common::Log, the file backend's writer).
    SlowLogStorage = 3, 0x800;
    /// The lists a command list jumps to are read by the decoder where they are in the
    /// emulated memory, as before, and not from the bytes taken along when the list was handed
    /// over (Pica::PicaCore::TakeCalledLists): a game that has been told the list is done may
    /// have rewritten them by then.
    LiveCalledLists = 3, 0x1000;
    /// Two draws are compared by all the float uniforms their vertex shader can read, as
    /// before, and not only by those that can reach what it puts out or what it branches on
    /// (Pica::PicaCore::FloatUniformsThatMatter).
    AllUniformsRead = 3, 0x2000;
    /// The recompiled code keeps the guest's r0 to r14 in the state in memory, as before: every
    /// block loads the ones it reads and stores the ones it writes. Without the switch they stay
    /// in registers of the host from block to block (Dynarmic::A32::UserConfig::
    /// pin_guest_registers; arm64 hosts).
    GuestRegistersInMemory = 3, 0x4000;
    /// With the guest's registers in the host's: a value computed for a guest register is made
    /// in a register of its own and then moved, as in the first form of it, and not made in
    /// the guest register's host register (write_into_guest_registers).
    GuestRegisterMoves = 3, 0x8000;
    /// A conditional branch of the guest is a block of recompiled code of its own, as before,
    /// and does not end the block of the instructions in front of it
    /// (Dynarmic::A32::UserConfig::fold_conditional_branches).
    LoneConditionalBranches = 3, 0x10000;
    /// The recompiled code keeps the guest's N, Z, C and V in the state in memory, as before, and
    /// not in the host's own flags from block to block
    /// (Dynarmic::A32::UserConfig::guest_flags_in_host_flags).
    GuestFlagsInMemory = 3, 0x20000;
    /// The recompiled code clears the host's floating point status before the floating point
    /// instructions of a block and merges it into the state in memory after them, as before,
    /// and does not keep the guest's cumulative flags in the host's register from block to
    /// block (Dynarmic::A32::UserConfig::fp_status_in_host).
    FpStatusInMemory = 3, 0x40000;
    /// A value that only passes between a floating point register of the guest and memory or
    /// a core register goes through a floating point register of the host, as before
    /// (Dynarmic::A32::UserConfig::fp_registers_through_general).
    FpRegistersThroughFp = 3, 0x80000;
    /// Calls of the guest note where they will return to in a small list and returns check it,
    /// as before, instead of a return looking its block up in the dispatcher's table where it
    /// stands (Dynarmic::A32::UserConfig::look_up_blocks_in_place).
    ReturnPredictionList = 3, 0x100000;
    /// The recompiled code keeps the guest's floating point registers in the state in memory,
    /// as before, and not S0 to S15 in registers of the host from block to block
    /// (Dynarmic::A32::UserConfig::pin_guest_fp_registers).
    GuestFpRegistersInMemory = 3, 0x200000;
    /// A conditional instruction of the guest ends the block of recompiled code before it, as
    /// before, and is not kept in that block with its code skipped where the condition does
    /// not hold (Dynarmic::A32::UserConfig::conditional_instructions_in_blocks).
    ConditionalInstructionsSplitBlocks = 3, 0x400000;
    /// For testing: the decoder thread waits three milliseconds before it carries out a fill,
    /// a transfer or a copy, so that the game, told it is done, is well ahead of it. Nothing
    /// the game does in that time may reach the command, and nothing the command does may
    /// come after what the game did later.
    SlowTransfers = 3, 0x800000;
    /// As before: what a fill, a transfer or a copy reads and writes is held for the decoder
    /// only from the first time the decoder has been at those pages, not from the hand-over of
    /// the command that names them; a copy done in software reads its source where it is, not
    /// the copy of a page that came with the command; and a copy between two places of the
    /// game's memory (DMA) does not wait for the commands handed over before it.
    UnheldCommandRanges = 3, 0x1000000;
    /// Vulkan, as before: a new image is not written when it is made. What a render pass that
    /// neither loads nor clears then draws into is whatever the image's memory held, the
    /// GPU's side data for it included (Vulkan::InitImages; with a Turnip that leaves an
    /// Adreno's compression flags as it finds them, this reset a Retroid Pocket 5 in
    /// Shinobi 3D). Read when an image is made.
    UnwrittenImages = 3, 0x4000000;
    /// For measuring: every instruction of the guest counts as one unit of emulated time, so
    /// that the time the emulated cores have run (GuestTicks) is the number of instructions
    /// they executed. Changes how fast the emulated processor is, and the recompiled code is
    /// neither taken from nor put into the store on disk.
    CountGuestInstructions = 3, 0x8000000;
    /// Accesses of a block that go by the same value of a register at fixed distances (the
    /// fields of a structure, the slots of the stack) share the host address of that value
    /// and are one host instruction each (Dynarmic::A32::UserConfig::share_host_addresses):
    /// 0.07 host instructions fewer for each guest instruction, by the count of what runs.
    /// Built and checked for giving the same results (2026-11-23). Off unless asked for
    /// here: it runs fewer instructions and takes the same time, on the fast cores of the
    /// Retroid Pocket 5 (time in recompiled code with and without it: Kid Icarus 1.09 against
    /// 1.10 s, Xenoblade 3.52 against 3.55 s, Luigi's Mansion 2 2.30 against 2.29 s) and on
    /// its slow, in-order cores (Kid Icarus 2.78 against 2.77-2.79 s). Read when a game's
    /// recompiler is made: set before the game starts.
    ShareHostAddresses = 3, 0x40000000;
    /// For telling where a mesh goes wrong: the vertex shader of every draw runs on the CPU
    /// (as with hardware shaders off in the settings, but for this run only), so that the
    /// host GPU gets vertices that are shaded already. A mesh that is right with this and
    /// wrong without has its fault in the host's vertex shader or in what that is given.
    CpuVertexShading = 3, 0x80000000;
    /// Code is translated when it is asked for and no sooner (Core::AheadTranslation). Read, like
    /// the next one, when a game's recompiler is made: set before the game starts.
    NoAheadTranslation = 4, 0x40;
    /// Five bits: parts of direct translation left out (UserConfig::direct_translation_without)
    TranslationWithout = 4, 0x1f00;
    /// Vulkan: the combiners of fragment shaders work in full precision, as before
    /// (Pica::Shader::Generator::SPIRV::FragmentModule)
    FullPrecisionCombiners = 4, 0x2000;
    /// Measurement only, the picture is wrong: draws sample an empty texture in place of every
    /// ETC1 and ETC1A4 one, which shows what sampling those costs the GPU at most (what keeping
    /// them compressed could save) (RasterizerVulkan::SyncTextureUnits)
    SkipEtcTextures = 4, 0x10000;
    /// Checking aid: every fourth list found unchanged is drawn after all, and what it draws is
    /// compared with what would have been put back (differences in the log)
    VerifyListRepeat = 4, 0x200000;
    /// Measuring aid: textures of one or two channels (I8, A8, I4, A4, IA8, IA4, RG8) are not
    /// sampled, an empty one stands in: what all their memory traffic costs, the most storing
    /// them in fewer bytes could save (pictures wrong)
    SkipNarrowTextures = 4, 0x400000;
    /// A render target the game shrinks to half when it shows it is drawn at half the scale only
    /// from 2x up, as before: below that it is drawn at the full scale and half its pixels are
    /// thrown away (VideoCore::RasterizerCache::ApplyDownscaledTargetScale)
    HalfScaleFromDouble = 4, 0x800000;
    /// The copy that keeps the first image of a scene drawn twice is carried out where the game
    /// has it, as before, also while nothing reads what it keeps (VideoCore::TwinPassRule)
    KeepSceneCopy = 4, 0x1000000;
    /// Measuring aid: only draws that write depth and neither blend nor test alpha are carried
    /// out where there is a depth buffer: how often a pixel is shaded by them alone, the part of
    /// the overdraw that drawing depth first could save (pictures wrong)
    OnlyOpaqueDraws = 4, 0x2000000;
    /// Checking aid: every frame gets its image on the render thread, also when one is at hand
    AlwaysLateImage = 4, 0x10000000;
    /// Vulkan: the draws of a render pass are recorded as they come, none of them first for its
    /// depth alone, whatever else is asked for (Vulkan::RasterizerVulkan::DepthFirst)
    NoDepthFirst = 4, 0x20000000;
    /// Checking and measuring aid for the above: depth is drawn first in every run of draws it
    /// can be drawn first in, without the turns that find out whether it pays
    AlwaysDepthFirst = 4, 0x40000000;
    /// Depth drawn first (Vulkan::RasterizerVulkan::DepthFirst): a draw whose depth was drawn
    /// first is drawn in its place with the test and the depth write the game gave it, not with
    /// the test at "equal" and depth not written
    DepthFirstKeepsTest = 5, 0x1;
    /// Checking aid, pictures wrong: a draw that writes depth and lets the colour below it show
    /// does not end a run of draws held back, as at first
    DepthFirstPastVeils = 5, 0x2;
    /// Depth drawn first: draws are held back only from the first whose depth can be drawn
    /// first, as at first, not from the first draw of the pass
    DepthFirstFromFirstSuch = 5, 0x4;
    /// Measuring aid: depth is drawn first with the draw's own fragment shader, its colour
    /// masked out, not with the one that leaves the colour out (what a GPU that cannot leave
    /// the fragment stage out of a draw pays for a shader whose result nobody uses)
    DepthFirstOwnShader = 5, 0x8;
    /// Checking aid: the order of a pass's draws as depth first takes them, in the log every
    /// few seconds
    DepthFirstOrderLog = 5, 0x10;
    /// Measuring aids: a draw whose depth was drawn first is drawn twice in its place, and the
    /// draws for depth alone are drawn twice: what each part costs, found by adding to the
    /// GPU's work (taking work away makes the GPU's clock drop, and times stop comparing)
    DepthFirstPlaceTwice = 5, 0x20;
    DepthFirstTwice = 5, 0x40;
    /// Depth drawn first: the draws for depth alone come in the game's order, as at first, not
    /// the last one first
    DepthFirstInGameOrder = 5, 0x80;
    /// Depth is drawn first where turns of frames with and without find that it pays. It is
    /// NOT done unless this is set (or AlwaysDepthFirst): see the note on the driver's hang at
    /// Vulkan::RasterizerVulkan::DepthFirst.
    DepthFirstByTurns = 5, 0x100;
    /// Checking aid: a watched write (`debug.azahar.watch`) stops the program at the end of the
    /// block of its store, not wherever the recompiler next looks: blocks are not linked. Read
    /// when a game's recompiler is made.
    PreciseMemoryHalts = 5, 0x400;
    /// Vulkan: the depth and stencil a command list left, put back when the list comes again
    /// unchanged, are copied into the target at once, as they were, not when something is about
    /// to read them: see Vulkan::TextureRuntime::CopyWhenUsed.
    EagerDepthPutBack = 5, 0x1000;
    /// Android: the emulated program's code is not run natively (Core::ARM_Native) even where the
    /// setting asks for it and the host can: the JIT runs it, as before. Read when a game starts.
    NoNativeExecution = 5, 0x2000;
    /// Vulkan: the source of a vertex shader new to the session is written on the thread that
    /// draws, as before, not by a worker with the draw left out meanwhile
    /// (Vulkan::ShaderDiskCache::UseProgrammableVertexShader)
    VertexSourcesWhileDrawing = 5, 0x10000;
    /// Vulkan, checking aid: every draw the stand-in fragment shader knows is drawn with it,
    /// whether its own pipeline is there or not (Vulkan::StandIn): to compare the pictures of
    /// the two and to see what the stand-in costs
    StandInForAll = 5, 0x200000;
    /// Vulkan: a draw whose pipeline is not built yet is drawn with the stand-in fragment
    /// shader, as with the setting for it at "on" (Vulkan::StandIn). Read when a game starts.
    StandInShaders = 5, 0x400000;
    /// Vulkan, measuring aid: draws with the stand-in fragment shader are shaded pixel by
    /// pixel also where the GPU can shade them more coarsely (SetStandInShadingRate). Read
    /// when a game starts.
    StandInAtFullRate = 5, 0x800000;
    /// Vulkan, measuring aid: no draw is drawn with the stand-in fragment shader, as with the
    /// setting for it at "off". Read when a game starts.
    NoStandInShaders = 5, 0x1000000;
    /// Vulkan, measuring aid: a draw left out for its vertex stage is left out, as before, also
    /// where the stand-in fragment shader could draw it with its vertices shaded on the CPU
    /// (Vulkan::RasterizerVulkan::StandInOnCpu)
    StandInNoCpuVertices = 5, 0x2000000;
    /// Vulkan, comparing aid: a screen shown smaller than its image is drawn with one filtered
    /// sample a pixel, as with the setting for supersampling off
    /// (Vulkan::RendererVulkan::Supersamples). Looked at with every frame.
    NoSupersampling = 5, 0x10000000;
    /// The look at which work is seen writes to the log, once each time this is set, what the
    /// last frame was made of: each kind of work once, whether it is needed, for which rows,
    /// and the step that reads what it makes (VideoCore::FrameLiveness::Explain).
    ExplainUnseenWork = 6, 0x4;
    /// The recompiled code is given the timer's ticks left in a slice as its own to count, as
    /// before, also where the two differ (a title at the New 3DS's clock, a CPU clock setting
    /// other than 100%): at three times the clock each run then uses a third of its slice
    /// (Core::Timing::Timer::GetInstructionTicksLeft). Looked at with every run: for comparing
    /// the two in one session.
    LegacySliceTicks = 6, 0x20;
    /// A checking aid: in two VBlanks of every 64 the draws the host would shade are treated as
    /// draws whose vertex shader's source is still being written, as the first draw with a new
    /// vertex shader is (RasterizerVulkan::SetupVertexShader): what a cold shader cache does to
    /// the picture, at known times and with the caches warm. With 128 only draws of up to six
    /// vertices, with 256 only larger ones, with 512 none of more than 24 (so 256 and 512: those
    /// of 7 to 24, the quads of a filter drawn several at a time). Looked at with every draw.
    VertexSourcesPendingByTurns = 6, 0x40;
    PendingByTurnsSmallOnly = 6, 0x80;
    PendingByTurnsLargeOnly = 6, 0x100;
    PendingByTurnsUpTo24 = 6, 0x200;
    /// Vulkan, a checking aid: every render pass is written to the log as it begins and ends
    /// (its framebuffer, the images it draws to, whether it clears or loads them), and with it
    /// every clear that is held back for a pass or carried out on its own, every image a surface
    /// leaves for another, and the image each screen is shown from: lines that begin "PassLog:"
    /// (Vulkan::RenderManager). For telling whether a wrong picture was asked for or was made
    /// of the right commands. Looked at with every pass.
    PassLog = 6, 0x2000;
    /// Vulkan, checking aids for a clear that a render pass does as it begins: just before such
    /// a pass, its colour image is cleared to magenta (the first) and its depth image to the
    /// nearest depth (the second), each as a clear by itself. Where the pass's own clear is
    /// carried out neither is seen; where it is lost, the picture is magenta, or nothing of the
    /// scene is drawn (Vulkan::RenderManager::BeginRendering).
    MarkColourBeforePassClear = 6, 0x10000;
    MarkDepthBeforePassClear = 6, 0x20000;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_two_share_a_bit() {
        let mut used = [0u32; 7];
        for (name, experiment) in Experiment::ALL {
            let (word, bits) = experiment.place();
            assert!((1..=6).contains(&word) && bits != 0, "{name}");
            assert_eq!(used[word] & bits, 0, "{name}");
            used[word] |= bits;
            assert_eq!(Experiment::by_name(name), Some(*experiment));
        }
        assert_eq!(Experiment::by_name("NoSuchThing"), None);
    }
}
