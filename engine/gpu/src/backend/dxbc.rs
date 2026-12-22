//! Compute shaders of Direct3D 11 (DXBC, shader model 5) to SPIR-V, for the ones frame generation takes
//! from the player's own Lossless.dll (see lossless.rs). It writes WGSL and lets naga, which the renderer
//! compiles its vertex shaders with, do the rest.
//!
//! Only what those shaders use is here: float and integer arithmetic, `if`, 2D textures and storage
//! images, one constant buffer and structured groupshared memory. Anything else is an error that names
//! it, so an update of the library that needs more fails at the import and not on screen.

use std::fmt::Write;

type Result<T> = std::result::Result<T, String>;

/// how many of each resource a shader declares, which are its bindings in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Bindings {
    pub buffers: u32,
    pub samplers: u32,
    pub sampled: u32,
    pub storage: u32,
}

/// `dxbc` as SPIR-V with an entry point `main`. `wants` is what the graph binds, and `format` the WGSL
/// format of the storage images. Bindings are numbered from 0: buffers, samplers, sampled images, storage.
pub(super) fn to_spirv(dxbc: &[u8], wants: Bindings, format: &str) -> Result<Vec<u32>> {
    let (source, has) = to_wgsl(dxbc, format)?;
    if has != wants {
        return Err(format!("it binds {has:?}, not {wants:?}"));
    }
    use naga::back::spv;
    use naga::valid::{Capabilities, ValidationFlags, Validator};
    let module = naga::front::wgsl::parse_str(&source).map_err(|error| error.emit_to_string(&source))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::all()).validate(&module).map_err(|error| error.emit_to_string(&source))?;
    let options = spv::Options {
        lang_version: (1, 3),
        flags: spv::WriterFlags::empty(),
        // the shaders write their groupshared memory before they read it
        zero_initialize_workgroup_memory: spv::ZeroInitializeWorkgroupMemoryMode::None,
        ..spv::Options::default()
    };
    let pipeline = spv::PipelineOptions { shader_stage: naga::ShaderStage::Compute, entry_point: "main".into() };
    spv::write_vec(&module, &info, &options, Some(&pipeline)).map_err(|error| error.to_string())
}

/// the instruction words of the shader's SHEX (or SHDR) chunk, without the two of its header.
fn program(dxbc: &[u8]) -> Result<Vec<u32>> {
    let word = |at: usize| dxbc.get(at..at.checked_add(4)?).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if dxbc.get(..4) != Some(b"DXBC") {
        return Err("it is not DXBC".into());
    }
    let chunks = word(28).ok_or("it is cut short")?.min(64) as usize;
    for chunk in 0..chunks {
        let at = word(32 + 4 * chunk).ok_or("it is cut short")? as usize;
        let name = dxbc.get(at..at.saturating_add(4)).ok_or("it is cut short")?;
        if name != b"SHEX" && name != b"SHDR" {
            continue;
        }
        let version = word(at + 8).ok_or("it is cut short")?;
        if version >> 16 != 5 {
            return Err("it is not a compute shader".into());
        }
        let words = word(at + 12).ok_or("it is cut short")? as usize;
        return (2..words).map(|i| word(at + 8 + 4 * i).ok_or_else(|| "it is cut short".to_owned())).collect();
    }
    Err("it has no code".into())
}

/// how an instruction reads or writes its registers, which hold bits.
#[derive(Clone, Copy, PartialEq)]
enum As {
    F,
    I,
    U,
}

impl As {
    fn name(self) -> &'static str {
        match self {
            As::F => "f32",
            As::I => "i32",
            As::U => "u32",
        }
    }
}

const TEMP: u32 = 0;
const IMMEDIATE: u32 = 4;
const SAMPLER: u32 = 6;
const TEXTURE: u32 = 7;
const CONSTANT: u32 = 8;
const NULL: u32 = 13;
const STORAGE: u32 = 30;
const SHARED: u32 = 31;
const THREAD: u32 = 32;
const THREAD_IN_GROUP: u32 = 34;

struct Operand {
    kind: u32,
    index: [u32; 2],
    /// the components a destination writes.
    mask: u32,
    /// which component of the register each of a source's four is.
    swizzle: [usize; 4],
    value: [u32; 4],
    negate: bool,
    absolute: bool,
}

struct Reader<'a> {
    words: &'a [u32],
    at: usize,
}

impl Reader<'_> {
    fn next(&mut self) -> Result<u32> {
        let word = *self.words.get(self.at).ok_or("an instruction is cut short")?;
        self.at += 1;
        Ok(word)
    }

    fn operand(&mut self) -> Result<Operand> {
        let token = self.next()?;
        let mut modifier = 0;
        let mut more = token >> 31 != 0;
        while more {
            let extended = self.next()?;
            if extended & 0x3f == 1 {
                modifier = extended >> 6 & 0xff;
            }
            more = extended >> 31 != 0;
        }
        let bits = token >> 4 & 0xff;
        let component = |i: u32| (bits >> (2 * i) & 3) as usize;
        let four = token & 3 == 2;
        let (mask, swizzle) = match (four, token >> 2 & 3) {
            (false, _) => (1, [0; 4]),
            (true, 0) => (bits & 0xf, [0, 1, 2, 3]),
            (true, 1) => (0xf, [component(0), component(1), component(2), component(3)]),
            (true, 2) => (1 << component(0), [component(0); 4]),
            _ => return Err("an operand selects its components in a way unknown here".into()),
        };
        let kind = token >> 12 & 0xff;
        let mut operand =
            Operand { kind, index: [0; 2], mask, swizzle, value: [0; 4], negate: modifier & 1 != 0, absolute: modifier & 2 != 0 };
        if kind == IMMEDIATE {
            if four {
                for value in &mut operand.value {
                    *value = self.next()?;
                }
                operand.swizzle = [0, 1, 2, 3];
            } else {
                operand.value = [self.next()?; 4];
            }
        }
        let dimensions = (token >> 20 & 3) as usize;
        if dimensions > 2 {
            return Err("an operand has three indices".into());
        }
        for dimension in 0..dimensions {
            if token >> (22 + 3 * dimension) & 7 != 0 {
                return Err("a register is indexed by another".into());
            }
            operand.index[dimension] = self.next()?;
        }
        Ok(operand)
    }
}

/// limits on what a shader may declare, far over what the known ones do.
const MOST_TEMPS: u32 = 256;
const MOST_CONSTANTS: u32 = 256;
const MOST_SHARED: u32 = 8192;

#[derive(Default)]
struct Writer {
    temps: u32,
    buffers: Vec<(u32, u32)>,
    samplers: Vec<u32>,
    sampled: Vec<u32>,
    storage: Vec<u32>,
    /// the groupshared memory's stride and count.
    shared: Option<(u32, u32)>,
    group: Option<[u32; 3]>,
    body: String,
    /// `if`s not yet closed.
    open: u32,
    /// names given to values so far.
    values: u32,
}

const XYZW: [char; 4] = ['x', 'y', 'z', 'w'];

/// `vec3<f32>`, or `f32` for one.
fn vector(kind: As, count: usize) -> String {
    match count {
        1 => kind.name().to_owned(),
        _ => format!("vec{count}<{}>", kind.name()),
    }
}

fn components(mask: u32) -> Vec<usize> {
    (0..4).filter(|i| mask >> i & 1 != 0).collect()
}

impl Writer {
    /// the bits of the source's components that `lanes` of an instruction read, as `kind`.
    fn read(&self, from: &Operand, kind: As, lanes: &[usize]) -> Result<String> {
        let picks: Vec<usize> = lanes.iter().map(|&lane| from.swizzle[lane]).collect();
        let suffix = || picks.iter().map(|&i| XYZW[i]).collect::<String>();
        let bits = match from.kind {
            TEMP if from.index[0] < self.temps => format!("r{}.{}", from.index[0], suffix()),
            IMMEDIATE => {
                let values: Vec<String> = picks.iter().map(|&i| format!("{}u", from.value[i])).collect();
                format!("{}({})", vector(As::U, picks.len()), values.join(", "))
            }
            CONSTANT if self.buffers.iter().any(|&(slot, size)| slot == from.index[0] && from.index[1] < size) => {
                format!("cb{}[{}].{}", from.index[0], from.index[1], suffix())
            }
            THREAD => format!("thread.{}", suffix()),
            THREAD_IN_GROUP => format!("inner.{}", suffix()),
            other => return Err(format!("it reads a register of kind {other} that it does not declare")),
        };
        let mut value = match kind {
            As::U => bits,
            _ => format!("bitcast<{}>({bits})", vector(kind, picks.len())),
        };
        if from.absolute {
            value = format!("abs({value})");
        }
        if from.negate {
            value = match kind {
                As::U => format!("(~{value} + {}(1u))", vector(kind, picks.len())),
                _ => format!("(-{value})"),
            };
        }
        Ok(value)
    }

    fn name(&mut self) -> String {
        self.values += 1;
        format!("v{}", self.values)
    }

    /// writes a value of as many components as the destination's mask has into it.
    fn write(&mut self, to: &Operand, kind: As, value: &str) -> Result<()> {
        if to.kind == NULL {
            return Ok(());
        }
        if to.kind != TEMP || to.index[0] >= self.temps {
            return Err(format!("it writes a register of kind {} that it does not declare", to.kind));
        }
        let lanes = components(to.mask);
        let bits = match kind {
            As::U => value.to_owned(),
            _ => format!("bitcast<{}>({value})", vector(As::U, lanes.len())),
        };
        let register = to.index[0];
        match lanes[..] {
            [] => {}
            [one] => self.line(&format!("r{register}.{} = {bits};", XYZW[one])),
            [_, _, _, _] => self.line(&format!("r{register} = {bits};")),
            _ => {
                let name = self.name();
                self.line(&format!("let {name} = {bits};"));
                for (i, &lane) in lanes.iter().enumerate() {
                    self.line(&format!("r{register}.{} = {name}.{};", XYZW[lane], XYZW[i]));
                }
            }
        }
        Ok(())
    }

    fn line(&mut self, text: &str) {
        self.body.push_str(text);
        self.body.push('\n');
    }

    fn slot(list: &[u32], operand: &Operand, kind: u32) -> Result<u32> {
        match operand.kind == kind && list.contains(&operand.index[0]) {
            true => Ok(operand.index[0]),
            false => Err(format!("it uses a resource of kind {} that it does not declare", operand.kind)),
        }
    }

    /// where in the groupshared memory an element's byte offset is, in words, kept inside it.
    fn shared_at(&self, element: &Operand, offset: &Operand) -> Result<(String, u32)> {
        let (stride, count) = self.shared.ok_or("it uses groupshared memory it does not declare")?;
        let (element, offset) = (self.read(element, As::U, &[0])?, self.read(offset, As::U, &[0])?);
        Ok((format!("({element} * {}u + ({offset} >> 2u))", stride / 4), stride / 4 * count))
    }

    fn arithmetic(&mut self, code: u32, reader: &mut Reader<'_>) -> Result<()> {
        use As::{F, I, U};
        let to = reader.operand()?;
        let lanes = components(to.mask);
        // each source as the instruction reads it, and what it makes of them
        let (sources, result): (&[As], (As, fn(&[String], &str) -> String)) = match code {
            0 => (&[F, F], (F, |s, _| format!("({} + {})", s[0], s[1]))),
            1 => (&[U, U], (U, |s, _| format!("({} & {})", s[0], s[1]))),
            14 => (&[F, F], (F, |s, _| format!("({} / {})", s[0], s[1]))),
            25 => (&[F], (F, |s, _| format!("exp2({})", s[0]))),
            29 => (&[F, F], (U, |s, n| format!("select({n}(0u), {n}(0xffffffffu), {} >= {})", s[0], s[1]))),
            30 => (&[I, I], (I, |s, _| format!("({} + {})", s[0], s[1]))),
            32 => (&[I, I], (U, |s, n| format!("select({n}(0u), {n}(0xffffffffu), {} == {})", s[0], s[1]))),
            35 => (&[I, I, I], (I, |s, _| format!("({} * {} + {})", s[0], s[1], s[2]))),
            39 => (&[I, I], (U, |s, n| format!("select({n}(0u), {n}(0xffffffffu), {} != {})", s[0], s[1]))),
            41 => (&[U, U], (U, |s, n| format!("({} << ({} & {n}(31u)))", s[0], s[1]))),
            43 => (&[I], (F, |s, n| format!("{}({})", n.replace("u32", "f32"), s[0]))),
            47 => (&[F], (F, |s, _| format!("log2({})", s[0]))),
            50 => (&[F, F, F], (F, |s, _| format!("({} * {} + {})", s[0], s[1], s[2]))),
            51 => (&[F, F], (F, |s, _| format!("min({}, {})", s[0], s[1]))),
            52 => (&[F, F], (F, |s, _| format!("max({}, {})", s[0], s[1]))),
            54 => (&[U], (U, |s, _| s[0].clone())),
            55 => (&[U, U, U], (U, |s, n| format!("select({}, {}, {} != {n}(0u))", s[2], s[1], s[0]))),
            56 => (&[F, F], (F, |s, _| format!("({} * {})", s[0], s[1]))),
            85 => (&[U, U], (U, |s, n| format!("({} >> ({} & {n}(31u)))", s[0], s[1]))),
            86 => (&[U], (F, |s, n| format!("{}({})", n.replace("u32", "f32"), s[0]))),
            other => return Err(format!("it uses instruction {other}, which is not known here")),
        };
        // a mov with a modifier is one of floats
        let mut read = Vec::with_capacity(sources.len());
        let mut kind = result.0;
        for (i, &source) in sources.iter().enumerate() {
            let from = reader.operand()?;
            let moved = matches!((code, i), (54, 0) | (55, 1..)) && (from.negate || from.absolute);
            let value = self.read(&from, if moved { F } else { source }, &lanes)?;
            read.push(match (moved, code) {
                (true, 55) => format!("bitcast<{}>({value})", vector(U, lanes.len())),
                (true, _) => {
                    kind = F;
                    value
                }
                _ => value,
            });
        }
        if lanes.is_empty() {
            return Err("an instruction writes nothing".into());
        }
        let value = result.1(&read, &vector(U, lanes.len()));
        self.write(&to, kind, &value)
    }

    fn instruction(&mut self, token: u32, reader: &mut Reader<'_>) -> Result<()> {
        let code = token & 0x7ff;
        let mut offset = [0i32; 2];
        let mut more = token >> 31 != 0;
        while more {
            let extended = reader.next()?;
            if extended & 0x3f == 1 {
                let signed = |shift: u32| ((extended >> shift & 0xf) << 28) as i32 >> 28;
                offset = [signed(9), signed(13)];
            }
            more = extended >> 31 != 0;
        }
        match code {
            // dp3, dp4: one number in every component written
            16 | 17 => {
                let to = reader.operand()?;
                let lanes: &[usize] = if code == 16 { &[0, 1, 2] } else { &[0, 1, 2, 3] };
                let (a, b) = (reader.operand()?, reader.operand()?);
                let (a, b) = (self.read(&a, As::F, lanes)?, self.read(&b, As::F, lanes)?);
                let count = components(to.mask).len().max(1);
                self.write(&to, As::F, &format!("{}(dot({a}, {b}))", vector(As::F, count)))?;
            }
            18 => {
                if self.open == 0 {
                    return Err("an else has no if".into());
                }
                self.line("} else {");
            }
            21 => {
                self.open = self.open.checked_sub(1).ok_or("an endif has no if")?;
                self.line("}");
            }
            31 => {
                let on = reader.operand()?;
                let on = self.read(&on, As::U, &[0])?;
                self.line(&format!("if {on} {} 0u {{", if token >> 18 & 1 != 0 { "!=" } else { "==" }));
                self.open += 1;
                if self.open > 64 {
                    return Err("its ifs are nested too deeply".into());
                }
            }
            // imul and udiv write two results each, one of which may be thrown away
            38 => {
                let (high, low, a, b) = (reader.operand()?, reader.operand()?, reader.operand()?, reader.operand()?);
                if high.kind != NULL {
                    return Err("it uses the high half of a product".into());
                }
                let lanes = components(low.mask);
                let (a, b) = (self.read(&a, As::I, &lanes)?, self.read(&b, As::I, &lanes)?);
                self.write(&low, As::I, &format!("({a} * {b})"))?;
            }
            78 => {
                let (quotient, rest, a, b) = (reader.operand()?, reader.operand()?, reader.operand()?, reader.operand()?);
                let mut writes = Vec::new();
                // both are of the registers as they were
                for (to, sign) in [(&quotient, '/'), (&rest, '%')] {
                    if to.kind == NULL {
                        continue;
                    }
                    let lanes = components(to.mask);
                    let of = vector(As::U, lanes.len());
                    let (a, b, name) = (self.read(&a, As::U, &lanes)?, self.read(&b, As::U, &lanes)?, self.name());
                    // Direct3D gives all ones for a division by zero
                    self.line(&format!(
                        "let {name} = select({a} {sign} max({b}, {of}(1u)), {of}(0xffffffffu), {b} == {of}(0u));"
                    ));
                    writes.push((to, name));
                }
                for (to, name) in writes {
                    self.write(to, As::U, &name)?;
                }
            }
            // ret
            62 => match self.open {
                0 => {}
                _ => self.line("return;"),
            },
            // resinfo: the size of the first level
            61 => {
                if token >> 11 & 3 != 0 {
                    return Err("it asks for a texture's size as something other than floats".into());
                }
                let (to, _level, of) = (reader.operand()?, reader.operand()?, reader.operand()?);
                let slot = Self::slot(&self.sampled, &of, TEXTURE)?;
                let name = self.name();
                self.line(&format!("let {name} = vec4<f32>(vec2<f32>(textureDimensions(t{slot}, 0)), 0.0, 1.0);"));
                let picks: String = components(to.mask).iter().map(|&lane| XYZW[of.swizzle[lane]]).collect();
                self.write(&to, As::F, &format!("{name}.{picks}"))?;
            }
            // sample_l
            72 => {
                let (to, place, of) = (reader.operand()?, reader.operand()?, reader.operand()?);
                let (with, level) = (reader.operand()?, reader.operand()?);
                let (slot, sampler) = (Self::slot(&self.sampled, &of, TEXTURE)?, Self::slot(&self.samplers, &with, SAMPLER)?);
                let (place, level) = (self.read(&place, As::F, &[0, 1])?, self.read(&level, As::F, &[0])?);
                let moved = if offset == [0; 2] { String::new() } else { format!(", vec2<i32>({}, {})", offset[0], offset[1]) };
                let name = self.name();
                self.line(&format!("let {name} = textureSampleLevel(t{slot}, s{sampler}, {place}, {level}{moved});"));
                let picks: String = components(to.mask).iter().map(|&lane| XYZW[of.swizzle[lane]]).collect();
                self.write(&to, As::F, &format!("{name}.{picks}"))?;
            }
            // sync: only the one with both its group barriers
            190 => match token >> 11 & 0xf {
                3 => self.line("workgroupBarrier();"),
                flags => return Err(format!("it uses barrier {flags:#x}, which is not known here")),
            },
            // store_uav_typed
            164 => {
                let (to, place, value) = (reader.operand()?, reader.operand()?, reader.operand()?);
                let slot = Self::slot(&self.storage, &to, STORAGE)?;
                let (place, value) = (self.read(&place, As::U, &[0, 1])?, self.read(&value, As::F, &[0, 1, 2, 3])?);
                self.line(&format!("textureStore(u{slot}, {place}, {value});"));
            }
            // ld_structured, store_structured, on groupshared memory. what is out of it reads as zero
            // and is not written, as Direct3D has it
            167 => {
                let (to, element, at, of) = (reader.operand()?, reader.operand()?, reader.operand()?, reader.operand()?);
                if of.kind != SHARED {
                    return Err("it reads a structured buffer".into());
                }
                let (at, size) = self.shared_at(&element, &at)?;
                let name = self.name();
                self.line(&format!("let {name} = {at};"));
                let words: Vec<String> = components(to.mask)
                    .iter()
                    .map(|&lane| {
                        let word = of.swizzle[lane];
                        format!("select(0u, g[min({name} + {word}u, {}u)], {name} + {word}u < {size}u)", size - 1)
                    })
                    .collect();
                self.write(&to, As::U, &format!("{}({})", vector(As::U, words.len().max(1)), words.join(", ")))?;
            }
            168 => {
                let (to, element, at, value) = (reader.operand()?, reader.operand()?, reader.operand()?, reader.operand()?);
                if to.kind != SHARED {
                    return Err("it writes a structured buffer".into());
                }
                let (at, size) = self.shared_at(&element, &at)?;
                let name = self.name();
                self.line(&format!("let {name} = {at};"));
                for lane in components(to.mask) {
                    let value = self.read(&value, As::U, &[lane])?;
                    self.line(&format!("if {name} + {lane}u < {size}u {{ g[{name} + {lane}u] = {value}; }}"));
                }
            }
            // the declarations
            88 | 156 => {
                if token >> 11 & 0x1f != 3 {
                    return Err("it uses a texture that is not 2D".into());
                }
                let slot = reader.operand()?.index[0];
                if reader.next()? & 0xffff != 0x5555 {
                    return Err("it uses a texture that is not of floats".into());
                }
                let list = if code == 88 { &mut self.sampled } else { &mut self.storage };
                list.push(slot);
            }
            89 => {
                let buffer = reader.operand()?;
                if buffer.index[1] == 0 || buffer.index[1] > MOST_CONSTANTS {
                    return Err("its constants have an impossible size".into());
                }
                self.buffers.push((buffer.index[0], buffer.index[1]));
            }
            90 => {
                let slot = reader.operand()?.index[0];
                self.samplers.push(slot);
            }
            95 => {
                let kind = reader.operand()?.kind;
                if kind != THREAD && kind != THREAD_IN_GROUP {
                    return Err(format!("it takes an input of kind {kind}, which is not known here"));
                }
            }
            104 => {
                self.temps = reader.next()?;
                if self.temps > MOST_TEMPS {
                    return Err("it uses too many registers".into());
                }
            }
            106 => {}
            155 => {
                let size = [reader.next()?, reader.next()?, reader.next()?];
                if size.iter().any(|&side| side == 0 || side > 1024) {
                    return Err("its groups have an impossible size".into());
                }
                self.group = Some(size);
            }
            160 => {
                let _ = reader.operand()?;
                let (stride, count) = (reader.next()?, reader.next()?);
                let words = (stride / 4).checked_mul(count).filter(|&words| words > 0 && words <= MOST_SHARED);
                if self.shared.is_some() || stride % 4 != 0 || words.is_none() {
                    return Err("its groupshared memory is not of a kind known here".into());
                }
                self.shared = Some((stride, count));
            }
            _ => self.arithmetic(code, reader)?,
        }
        Ok(())
    }
}

fn to_wgsl(dxbc: &[u8], format: &str) -> Result<(String, Bindings)> {
    let words = program(dxbc)?;
    let mut writer = Writer::default();
    let mut at = 0;
    while at < words.len() {
        let token = words[at];
        let length = match token & 0x7ff {
            // custom data: comments and the like carry their length in the next word
            53 => words.get(at + 1).copied().unwrap_or(0) as usize,
            _ => (token >> 24 & 0x7f) as usize,
        };
        let end = at.checked_add(length).filter(|&end| length > 0 && end <= words.len()).ok_or("an instruction is cut short")?;
        if token & 0x7ff != 53 {
            writer.instruction(token, &mut Reader { words: &words[..end], at: at + 1 })?;
        }
        at = end;
    }
    if writer.open != 0 {
        return Err("an if is not closed".into());
    }
    let [x, y, z] = writer.group.ok_or("it has no group size")?;
    let mut out = String::new();
    let mut binding = 0;
    let mut bind = |out: &mut String, what: String| {
        let _ = writeln!(out, "@group(0) @binding({binding}) {what}");
        binding += 1;
    };
    for (slot, size) in &writer.buffers {
        bind(&mut out, format!("var<uniform> cb{slot}: array<vec4<u32>, {size}>;"));
    }
    for slot in &writer.samplers {
        bind(&mut out, format!("var s{slot}: sampler;"));
    }
    for slot in &writer.sampled {
        bind(&mut out, format!("var t{slot}: texture_2d<f32>;"));
    }
    for slot in &writer.storage {
        bind(&mut out, format!("var u{slot}: texture_storage_2d<{format}, write>;"));
    }
    if let Some((stride, count)) = writer.shared {
        let _ = writeln!(out, "var<workgroup> g: array<u32, {}>;", stride / 4 * count);
    }
    let _ = writeln!(out, "@compute @workgroup_size({x}, {y}, {z})");
    let _ = writeln!(out, "fn main(@builtin(global_invocation_id) thread_id: vec3<u32>, @builtin(local_invocation_id) inner_id: vec3<u32>) {{");
    let _ = writeln!(out, "let thread = vec4<u32>(thread_id, 0u);\nlet inner = vec4<u32>(inner_id, 0u);");
    for register in 0..writer.temps {
        let _ = writeln!(out, "var r{register}: vec4<u32>;");
    }
    out.push_str(&writer.body);
    out.push_str("}\n");
    let bindings = Bindings {
        buffers: writer.buffers.len() as u32,
        samplers: writer.samplers.len() as u32,
        sampled: writer.sampled.len() as u32,
        storage: writer.storage.len() as u32,
    };
    Ok((out, bindings))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const fn token(code: u32, words: u32) -> u32 {
        code | words << 24
    }

    /// a shader that samples its one texture, puts the constant buffer's w through an if and writes
    /// the picture it is bound to, put together by hand.
    pub(crate) fn example() -> Vec<u8> {
        let temp = |mask: u32| 0x0010_0002 | mask << 4;
        let code: Vec<u32> = [
            &[token(89, 4) | 1 << 11, 0x0020_8e46, 0, 2][..],
            &[token(90, 3), 0x0010_6000, 0],
            &[token(88, 4) | 3 << 11, 0x0010_7000, 0, 0x5555],
            &[token(156, 4) | 3 << 11, 0x0011_e000, 0, 0x5555],
            &[token(95, 2), 0x0002_0032],
            &[token(104, 2), 2],
            &[token(155, 4), 8, 8, 1],
            // utof r0.xy, thread.xy
            &[token(86, 4), temp(3), 0, 0x0002_0e46],
            // mad r0.xy, r0.xy, l(2, 2, 0, 0), -r0.xy
            &[token(50, 13), temp(3), 0, 0x0010_0e46, 0, 0x0000_4002, 2.0f32.to_bits(), 2.0f32.to_bits(), 0, 0, 0x8010_0e46, 0x41, 0],
            // sample_l r1.xyzw, r0.xyxx, t0.xyzw, s0, l(0), a texel to the right and up
            &[token(72, 12) | 1 << 31, 1 | 1 << 9 | 0xf << 13, temp(0xf), 1, 0x0010_0046, 0, 0x0010_7e46, 0, 0x0010_6000, 0, 0x0000_4001, 0],
            // if_nz cb0[1].w
            &[token(31, 4) | 1 << 18, 0x0020_803a, 0, 1],
            // mov r1.yz, r1.zzyy
            &[token(54, 5), temp(0b110), 1, 0x0010_05a6, 1],
            &[token(21, 1)],
            // store_uav_typed u0.xyzw, thread.xyyy, r1.xyzw
            &[token(164, 6), 0x0011_e0f2, 0, 0x0002_0546, 0x0010_0e46, 1],
            &[token(62, 1)],
        ]
        .concat();
        let mut dxbc = b"DXBC".to_vec();
        dxbc.resize(28, 0);
        for word in [1, 36] {
            dxbc.extend(u32::to_le_bytes(word));
        }
        dxbc.extend(b"SHEX");
        let words = code.len() as u32 + 2;
        for word in [words * 4, 5 << 16 | 0x50, words].into_iter().chain(code) {
            dxbc.extend(word.to_le_bytes());
        }
        dxbc
    }

    pub(crate) const EXAMPLE: Bindings = Bindings { buffers: 1, samplers: 1, sampled: 1, storage: 1 };

    #[test]
    fn a_shader_becomes_spirv_that_binds_what_it_declares() {
        let spirv = to_spirv(&example(), EXAMPLE, "rgba8unorm").unwrap();
        assert_eq!(spirv[0], 0x0723_0203);
        let (source, _) = to_wgsl(&example(), "rgba8unorm").unwrap();
        for part in ["vec2<i32>(1, -1)", "if cb0[1].w != 0u {", "r1.y = v", "(-bitcast<vec2<f32>>(r0.xy))", "@binding(3) var u0"] {
            assert!(source.contains(part), "no {part} in\n{source}");
        }
        assert!(to_spirv(&example(), Bindings { sampled: 2, ..EXAMPLE }, "rgba8unorm").is_err());
    }

    #[test]
    fn a_shader_cut_short_or_changed_anywhere_is_an_error_and_no_panic() {
        let whole = example();
        for end in 0..whole.len() {
            assert!(to_wgsl(&whole[..end], "rgba8unorm").is_err());
        }
        for at in 0..whole.len() {
            for bit in 0..8 {
                let mut changed = whole.clone();
                changed[at] ^= 1 << bit;
                let _ = to_wgsl(&changed, "rgba8unorm");
            }
        }
    }
}
