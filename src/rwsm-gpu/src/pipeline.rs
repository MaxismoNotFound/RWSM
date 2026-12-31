//! The Mac's pipelines on Vulkan. Shaders are translated and compiled away from the thread that takes the Mac's commands; whoever needs one before it is ready waits for it.
use crate::formats::{attribute, Class};
use crate::state::Fields;
use crate::vulkan::{Buffer, Vulkan, Where, GENERAL};
use crate::{cache, Binding, Dim, Result, Shader, Stage};
use ash::vk;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

/// A shader as macOS sent it.
pub type Library = Vec<u8>;

/// A translated shader, ready for a pipeline. `constants`: its own, in the GPU's memory.
pub struct Module { vulkan: Arc<Vulkan>, pub shader: Shader, raw: vk::ShaderModule, pub set: vk::DescriptorSetLayout, pub constants: Option<Buffer> }

pub fn kind(b: &Binding) -> vk::DescriptorType {
    match b { Binding::Table => vk::DescriptorType::UNIFORM_BUFFER, Binding::Texture { texture, .. } if texture.dim == Dim::Buffer => if texture.storage { vk::DescriptorType::STORAGE_TEXEL_BUFFER } else { vk::DescriptorType::UNIFORM_TEXEL_BUFFER }, Binding::Texture { texture, .. } if texture.storage => vk::DescriptorType::STORAGE_IMAGE, Binding::Texture { .. } => vk::DescriptorType::SAMPLED_IMAGE, _ => vk::DescriptorType::SAMPLER }
}

impl Module {
    fn new(v: &Arc<Vulkan>, folder: &Option<PathBuf>, library: &Library, varyings: &[String], stage: Stage) -> Result<Module> { unsafe {
        let shader = match folder { Some(f) => cache::translate(f, library, varyings), None => crate::translate(library, varyings) }?;
        if shader.stage != stage { return Err(format!("a {:?} shader instead of a {stage:?} shader", shader.stage)); }
        // shortcut: what macOS writes into argument buffers isn't known, and an address of the Mac's in there would end the PC's GPU driver. Look at a real one before this is allowed.
        if shader.listed { return Err("a shader with an argument buffer".into()); }
        let constants = if shader.constants.is_empty() { None } else { let b = Buffer::new(v, shader.constants.len() as u64, Where::Both)?; b.write(0, &shader.constants); Some(b) };
        let flag = match stage { Stage::Vertex => vk::ShaderStageFlags::VERTEX, Stage::Fragment => vk::ShaderStageFlags::FRAGMENT, Stage::Compute => vk::ShaderStageFlags::COMPUTE };
        let all: Vec<_> = shader.bindings.iter().enumerate().map(|(n, b)| vk::DescriptorSetLayoutBinding::default().binding(n as u32).descriptor_type(kind(b)).descriptor_count(1).stage_flags(flag)).collect();
        let gaps = vec![vk::DescriptorBindingFlags::PARTIALLY_BOUND; all.len()];
        let mut gaps = vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&gaps);
        let set = v.dev.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&all).push_next(&mut gaps), None).map_err(|e| v.wrong("a shader's bindings", e))?;
        let raw = v.dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&shader.code), None).map_err(|e| { v.dev.destroy_descriptor_set_layout(set, None); v.wrong("a shader", e) })?;
        Ok(Module { vulkan: v.clone(), shader, raw, set, constants })
    } }
}
impl Drop for Module { fn drop(&mut self) { unsafe { self.vulkan.dev.destroy_shader_module(self.raw, None); self.vulkan.dev.destroy_descriptor_set_layout(self.set, None); } } }

/// The shaders of a pipeline and Vulkan's description of what they need.
pub struct Parts { pub main: Module, pub fragment: Option<Module>, pub layout: vk::PipelineLayout }
impl Parts {
    fn new(main: Module, fragment: Option<Module>) -> Result<Parts> {
        let sets: Vec<_> = std::iter::once(main.set).chain(fragment.as_ref().map(|f| f.set)).collect();
        let v = main.vulkan.clone();
        let layout = unsafe { v.dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&sets), None) }.map_err(|e| v.wrong("a pipeline's layout", e))?;
        Ok(Parts { main, fragment, layout })
    }
}
impl Drop for Parts { fn drop(&mut self) { unsafe { self.main.vulkan.dev.destroy_pipeline_layout(self.layout, None); } } }

/// What Vulkan wants to know when a pipeline is made and Metal says only when it draws. `kind`: 0 points, 1 lines, 2 triangles. Formats are Metal's, 0 is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Target { pub kind: u8, pub lines: bool, pub clamp: bool, pub colors: [u16; 8], pub depth: u16, pub stencil: u16, pub samples: u8 }

type Made = Arc<OnceLock<Result<vk::Pipeline>>>;
/// How many threads make a pipeline or wait for one, for the log.
pub static MAKING: AtomicU32 = AtomicU32::new(0);
fn made(m: &Made, make: impl FnOnce() -> Result<vk::Pipeline>) -> Result<vk::Pipeline> {
    if let Some(p) = m.get() { return p.clone(); }
    MAKING.fetch_add(1, Relaxed);
    let p = m.get_or_init(make).clone();
    MAKING.fetch_sub(1, Relaxed);
    p
}

pub struct Render { vulkan: Arc<Vulkan>, folder: Option<PathBuf>, about: Vec<u8>, vertex: Library, fragment: Option<Library>, parts: OnceLock<Result<Parts>>, made: Mutex<HashMap<Target, Made>>, /// The strides are fixed, the slots of its buffers are needed to bind them.
    pub buffers: OnceLock<Vec<u32>> }

impl Render {
    pub fn new(v: &Arc<Vulkan>, folder: Option<PathBuf>, about: Vec<u8>, vertex: Library, fragment: Option<Library>) -> Render { Render { vulkan: v.clone(), folder, about, vertex, fragment, parts: OnceLock::new(), made: Default::default(), buffers: OnceLock::new() } }

    pub fn parts(&self) -> &Result<Parts> {
        self.parts.get_or_init(|| {
            let vertex = Module::new(&self.vulkan, &self.folder, &self.vertex, &[], Stage::Vertex)?;
            let fragment = self.fragment.as_ref().map(|f| Module::new(&self.vulkan, &self.folder, f, &vertex.shader.varyings, Stage::Fragment)).transpose()?;
            Parts::new(vertex, fragment)
        })
    }

    /// Before it is used: with what the pipeline itself says.
    pub fn prepare(&self) {
        let Some(f) = Fields::new(&self.about) else { return };
        let mut colors = [0; 8];
        for c in f.list(8) { if let Some(at) = colors.get_mut(c.or(0, 0) as usize) { *at = c.or(1, 0) as u16; } }
        let _ = self.on(Target { kind: match f.or(0xb, 0) { 1 => 0, 2 => 1, _ => 2 }, lines: false, clamp: false, colors, depth: f.or(9, 0) as u16, stencil: f.or(0xa, 0) as u16, samples: f.or(4, 1) as u8 });
    }

    pub fn on(&self, t: Target) -> Result<vk::Pipeline> {
        let place = self.made.lock().unwrap().entry(t).or_default().clone();
        made(&place, || self.make(t))
    }

    fn make(&self, t: Target) -> Result<vk::Pipeline> { unsafe {
        let v = &self.vulkan;
        let parts = self.parts().as_ref().map_err(|e| e.clone())?;
        let Some(f) = Fields::new(&self.about) else { return Err("a pipeline that can't be read".into()) };
        if f.get(0xc).is_some() || f.get(0xd).is_some() && f.or(0xd, 16) != 16 { return Err("a pipeline for curved surfaces".into()); }
        // What the corners are read from.
        let (mut attributes, mut bindings, mut rates) = (vec![], vec![], vec![]);
        if let Some(layout) = f.inside(3) {
            for a in layout.list(0) {
                let (slot, buffer) = (a.or(0, 0), a.or(3, 0));
                if !parts.main.shader.locations.iter().any(|l| l.0 == slot) { continue; }
                let Some(format) = attribute(a.or(1, 0)) else { return Err(format!("corners of Metal's format {}", a.or(1, 0))) };
                if buffer > 30 { return Err(format!("corners from buffer {buffer}")); }
                attributes.push(vk::VertexInputAttributeDescription { location: slot, binding: buffer, format, offset: a.or(2, 0) });
            }
            for b in layout.list(1) {
                let (slot, step, rate) = (b.or(0, 0), b.or(1, 1), b.or(2, 1));
                if !attributes.iter().any(|a| a.binding == slot) || bindings.iter().any(|x: &vk::VertexInputBindingDescription| x.binding == slot) { continue; }
                if step > 2 { return Err(format!("corners with Metal's step function {step}")); }
                // Step 0: the same for all corners.
                bindings.push(vk::VertexInputBindingDescription { binding: slot, stride: if step == 0 { 0 } else { b.or(3, 0) }, input_rate: if step == 1 { vk::VertexInputRate::VERTEX } else { vk::VertexInputRate::INSTANCE } });
                if step == 2 && rate != 1 { if !v.divisor { return Err("numbers that change every few instances, which this GPU can't".into()); } rates.push(vk::VertexInputBindingDivisorDescriptionKHR { binding: slot, divisor: rate }); }
            }
            if let Some(a) = attributes.iter().find(|a| !bindings.iter().any(|b| b.binding == a.binding)) { return Err(format!("corners from buffer {}, which isn't described", a.binding)); }
        }
        if let Some(l) = parts.main.shader.locations.iter().find(|l| !attributes.iter().any(|a| a.location == l.0)) { return Err(format!("corners without attribute {}", l.0)); }
        let _ = self.buffers.set(bindings.iter().map(|b| b.binding).collect());
        let mut divide = vk::PipelineVertexInputDivisorStateCreateInfoKHR::default().vertex_binding_divisors(&rates);
        let mut input = vk::PipelineVertexInputStateCreateInfo::default().vertex_binding_descriptions(&bindings).vertex_attribute_descriptions(&attributes);
        if !rates.is_empty() { input = input.push_next(&mut divide); }
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology([vk::PrimitiveTopology::POINT_LIST, vk::PrimitiveTopology::LINE_LIST, vk::PrimitiveTopology::TRIANGLE_LIST][t.kind as usize]);
        let raster = vk::PipelineRasterizationStateCreateInfo::default().depth_clamp_enable(t.clamp).polygon_mode(if t.lines { vk::PolygonMode::LINE } else { vk::PolygonMode::FILL }).line_width(1.0);
        let samples = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::from_raw(t.samples as u32)).alpha_to_coverage_enable(f.or(5, 0) != 0).alpha_to_one_enable(f.or(6, 0) != 0);

        let (mut mixes, mut formats) = (vec![], vec![]);
        let targets = f.list(8);
        for (n, &metal) in t.colors.iter().enumerate().take(t.colors.iter().rposition(|&c| c != 0).map_or(0, |n| n + 1)) {
            let mut mix = vk::PipelineColorBlendAttachmentState::default();
            if metal == 0 { mixes.push(mix); formats.push(vk::Format::UNDEFINED); continue; }
            let (format, alone) = v.format(metal)?;
            if alone { return Err("drawing into a texture that is only alpha, which this GPU can't".into()); }
            formats.push(format.vk);
            if let Some(c) = targets.iter().find(|c| c.or(0, 0) as usize == n) {
                let factor = |n, usual| {
                    use vk::BlendFactor as B;
                    [B::ZERO, B::ONE, B::SRC_COLOR, B::ONE_MINUS_SRC_COLOR, B::SRC_ALPHA, B::ONE_MINUS_SRC_ALPHA, B::DST_COLOR, B::ONE_MINUS_DST_COLOR, B::DST_ALPHA, B::ONE_MINUS_DST_ALPHA, B::SRC_ALPHA_SATURATE, B::CONSTANT_COLOR, B::ONE_MINUS_CONSTANT_COLOR, B::CONSTANT_ALPHA, B::ONE_MINUS_CONSTANT_ALPHA, B::SRC1_COLOR, B::ONE_MINUS_SRC1_COLOR, B::SRC1_ALPHA, B::ONE_MINUS_SRC1_ALPHA].get(c.or(n, usual) as usize).copied().unwrap_or(B::ONE)
                };
                let how = |n| vk::BlendOp::from_raw(c.or(n, 0).min(4) as i32);
                // Metal's bits: red 8, green 4, blue 2, alpha 1.
                // What the shader doesn't write stays as it is.
                let mask = if parts.fragment.as_ref().is_some_and(|f| f.shader.locations.iter().any(|l| l.0 as usize == n)) { c.or(9, 15) } else { 0 };
                mix = mix.color_write_mask(vk::ColorComponentFlags::from_raw((0..4).map(|n| (mask >> (3 - n) & 1) << n).sum())).blend_enable(c.or(2, 0) != 0 && format.class == Class::Float)
                    .src_color_blend_factor(factor(3, 1)).dst_color_blend_factor(factor(4, 0)).color_blend_op(how(5)).src_alpha_blend_factor(factor(6, 1)).dst_alpha_blend_factor(factor(7, 0)).alpha_blend_op(how(8));
            }
            mixes.push(mix);
        }
        let mix = vk::PipelineColorBlendStateCreateInfo::default().attachments(&mixes);
        let deep = |metal: u16| if metal == 0 { Ok(vk::Format::UNDEFINED) } else { v.format(metal).map(|f| f.0.vk) };
        let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats).depth_attachment_format(deep(t.depth)?).stencil_attachment_format(deep(t.stencil)?);
        let depth = vk::PipelineDepthStencilStateCreateInfo::default().max_depth_bounds(1.0);
        use vk::DynamicState as D;
        let later = [D::VIEWPORT_WITH_COUNT, D::SCISSOR_WITH_COUNT, D::LINE_WIDTH, D::DEPTH_BIAS, D::DEPTH_BIAS_ENABLE, D::BLEND_CONSTANTS, D::STENCIL_COMPARE_MASK, D::STENCIL_WRITE_MASK, D::STENCIL_REFERENCE, D::STENCIL_TEST_ENABLE, D::STENCIL_OP, D::CULL_MODE, D::FRONT_FACE, D::PRIMITIVE_TOPOLOGY, D::PRIMITIVE_RESTART_ENABLE, D::DEPTH_TEST_ENABLE, D::DEPTH_WRITE_ENABLE, D::DEPTH_COMPARE_OP];
        let later = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&later);
        let view = vk::PipelineViewportStateCreateInfo::default();
        let stages: Vec<_> = std::iter::once((vk::ShaderStageFlags::VERTEX, &parts.main)).chain(parts.fragment.as_ref().map(|f| (vk::ShaderStageFlags::FRAGMENT, f))).map(|(f, m)| vk::PipelineShaderStageCreateInfo::default().stage(f).module(m.raw).name(c"main")).collect();
        let info = vk::GraphicsPipelineCreateInfo::default().stages(&stages).vertex_input_state(&input).input_assembly_state(&assembly).viewport_state(&view).rasterization_state(&raster).multisample_state(&samples).depth_stencil_state(&depth).color_blend_state(&mix).dynamic_state(&later).layout(parts.layout).push_next(&mut rendering);
        v.dev.create_graphics_pipelines(v.cache, &[info], None).map(|p| p[0]).map_err(|e| v.wrong("a render pipeline", e.1))
    } }
}
impl Drop for Render { fn drop(&mut self) { for p in self.made.get_mut().unwrap().values() { if let Some(Ok(p)) = p.get() { unsafe { self.vulkan.dev.destroy_pipeline(*p, None); } } } } }

pub struct Compute { vulkan: Arc<Vulkan>, folder: Option<PathBuf>, library: Library, parts: OnceLock<Result<Parts>>, made: Mutex<HashMap<([u32; 3], Vec<(u32, u32)>), Made>> }
impl Compute {
    pub fn new(v: &Arc<Vulkan>, folder: Option<PathBuf>, library: Library) -> Compute { Compute { vulkan: v.clone(), folder, library, parts: OnceLock::new(), made: Default::default() } }
    pub fn parts(&self) -> &Result<Parts> { self.parts.get_or_init(|| Parts::new(Module::new(&self.vulkan, &self.folder, &self.library, &[], Stage::Compute)?, None)) }

    /// `room`: group memory from the program, slot and bytes.
    pub fn on(&self, group: [u32; 3], room: &[(u32, u32)]) -> Result<vk::Pipeline> {
        let place = self.made.lock().unwrap().entry((group, room.to_vec())).or_default().clone();
        made(&place, || unsafe {
            let (v, parts) = (&self.vulkan, self.parts().as_ref().map_err(|e| e.clone())?);
            // The size of a group, then how many parts each group memory has.
            let mut chosen: Vec<(u32, u32)> = (0..).zip(group).collect();
            for &(slot, unit) in &parts.main.shader.room {
                let Some(&(_, bytes)) = room.iter().find(|r| r.0 == slot) else { return Err(format!("group memory {slot} without a length")) };
                chosen.push((3 + slot, (bytes / unit.max(1)).max(1)));
            }
            let (entries, data): (Vec<_>, Vec<_>) = chosen.iter().enumerate().map(|(n, &(id, x))| (vk::SpecializationMapEntry { constant_id: id, offset: n as u32 * 4, size: 4 }, x.to_le_bytes())).unzip();
            let data = data.concat();
            let special = vk::SpecializationInfo::default().map_entries(&entries).data(&data);
            let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(parts.main.raw).name(c"main").specialization_info(&special);
            v.dev.create_compute_pipelines(v.cache, &[vk::ComputePipelineCreateInfo::default().stage(stage).layout(parts.layout)], None).map(|p| p[0]).map_err(|e| v.wrong("a compute pipeline", e.1))
        })
    }
}
impl Drop for Compute { fn drop(&mut self) { for p in self.made.get_mut().unwrap().values() { if let Some(Ok(p)) = p.get() { unsafe { self.vulkan.dev.destroy_pipeline(*p, None); } } } } }

/// How a texture is read. The numbers are Metal's; `compare`: used to compare, with which function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Sampling { pub address: [u8; 3], pub near: bool, pub far: bool, pub levels: u8, pub most: u8, pub compare: Option<u8>, pub lowest: u32, pub highest: u32, pub border: u8, pub pixels: bool }
impl Sampling {
    /// One that the program made.
    pub fn made(bits: u32, lowest: f32, highest: f32, compare: bool) -> Sampling {
        Sampling { address: [8, 12, 16].map(|n| (bits >> n & 15) as u8), near: bits >> 2 & 3 != 0, far: bits & 3 != 0, levels: (bits >> 24 & 3) as u8, most: (bits >> 26 & 31) as u8, compare: compare.then_some((bits >> 5 & 7) as u8), lowest: lowest.to_bits(), highest: highest.to_bits(), border: (bits >> 20 & 3) as u8, pixels: bits >> 31 == 0 }
    }
    /// One that is written in a shader, which has other numbers for the same. The shader does the pixels itself.
    pub fn written(bits: u64, compare: bool) -> Sampling {
        let half = |b: u64| { let (e, m) = ((b >> 10 & 31) as i32, (b & 1023) as f32); let x = if e == 0 { m / 1024.0 * 2f32.powi(-14) } else { (1.0 + m / 1024.0) * 2f32.powi(e - 15) }; if b >> 15 & 1 == 1 { -x } else { x } };
        let border = (bits >> 56 & 3) as u8;
        Sampling { address: [0, 3, 6].map(|n| match bits >> n & 7 { 0 => 5, 1 => 0, 2 => 2, _ => 3 }), near: bits >> 9 & 3 == 1, far: bits >> 11 & 3 == 1, levels: (bits >> 13 & 3) as u8, most: (bits >> 20 & 15) as u8 + 1, compare: compare.then_some(match bits >> 16 & 15 { 1 => 1, 2 => 3, 3 => 4, 4 => 6, 5 => 2, 6 => 5, 7 => 7, _ => 0 }), lowest: half(bits >> 24 & 0xffff).to_bits(), highest: half(bits >> 40 & 0xffff).to_bits(), border, pixels: false }
    }
}
pub struct Sampler { vulkan: Arc<Vulkan>, pub raw: vk::Sampler }
impl Sampler {
    pub fn new(v: &Arc<Vulkan>, s: &Sampling) -> Result<Sampler> {
        use vk::SamplerAddressMode as A;
        let edge = |n: u8| match n { 0 => A::CLAMP_TO_EDGE, 1 => A::MIRROR_CLAMP_TO_EDGE, 2 => A::REPEAT, 3 => A::MIRRORED_REPEAT, _ => A::CLAMP_TO_BORDER };
        let filter = |l: bool| if l { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        // Mode 4 always means zeros.
        let border = if s.address.contains(&4) { vk::BorderColor::FLOAT_TRANSPARENT_BLACK } else { [vk::BorderColor::FLOAT_TRANSPARENT_BLACK, vk::BorderColor::FLOAT_OPAQUE_BLACK, vk::BorderColor::FLOAT_OPAQUE_WHITE, vk::BorderColor::FLOAT_TRANSPARENT_BLACK][s.border as usize & 3] };
        let number = |b: u32| { let x = f32::from_bits(b); if x.is_finite() { x.clamp(0.0, 1000.0) } else { 0.0 } };
        let (lowest, highest) = (number(s.lowest), number(s.highest));
        let most = (s.most as f32).min(v.limits.max_sampler_anisotropy);
        let mut info = vk::SamplerCreateInfo::default().address_mode_u(edge(s.address[0])).address_mode_v(edge(s.address[1])).address_mode_w(edge(s.address[2])).mag_filter(filter(s.near)).min_filter(filter(s.far)).mipmap_mode(if s.levels == 2 { vk::SamplerMipmapMode::LINEAR } else { vk::SamplerMipmapMode::NEAREST }).border_color(border)
            .compare_enable(s.compare.is_some()).compare_op(vk::CompareOp::from_raw(s.compare.unwrap_or(0) as i32)).anisotropy_enable(most > 1.0).max_anisotropy(most.max(1.0))
            // Without levels a quarter still lets Vulkan tell shrinking from enlarging, and rounds to level 0.
            .min_lod(if s.levels == 0 { 0.0 } else { lowest }).max_lod(if s.levels == 0 { 0.25 } else { highest.max(lowest) });
        if s.pixels {
            // Vulkan allows only this for coordinates in pixels.
            let flat = |n: u8| if n >= 4 { A::CLAMP_TO_BORDER } else { A::CLAMP_TO_EDGE };
            info = info.unnormalized_coordinates(true).min_filter(filter(s.near)).address_mode_u(flat(s.address[0])).address_mode_v(flat(s.address[1])).mipmap_mode(vk::SamplerMipmapMode::NEAREST).min_lod(0.0).max_lod(0.0).anisotropy_enable(false).compare_enable(false);
        }
        Ok(Sampler { vulkan: v.clone(), raw: unsafe { v.dev.create_sampler(&info, None) }.map_err(|e| v.wrong("a sampler", e))? })
    }
}
impl Drop for Sampler { fn drop(&mut self) { unsafe { self.vulkan.dev.destroy_sampler(self.raw, None); } } }

/// What goes into a place of a descriptor set. None: nothing, which reads as zeros where the GPU can do that.
#[derive(Clone, Copy)]
pub enum Fill { Image(vk::ImageView), Sampler(vk::Sampler), Table(vk::Buffer, u64), Texels(vk::BufferView), None }
pub fn fill(v: &Vulkan, set: vk::DescriptorSet, module: &Module, with: &[Fill]) {
    let images: Vec<_> = with.iter().map(|w| [match *w { Fill::Image(i) => vk::DescriptorImageInfo::default().image_view(i).image_layout(GENERAL), Fill::Sampler(s) => vk::DescriptorImageInfo::default().sampler(s), _ => vk::DescriptorImageInfo::default() }]).collect();
    let buffers: Vec<_> = with.iter().map(|w| [if let Fill::Table(buffer, offset) = *w { vk::DescriptorBufferInfo { buffer, offset, range: crate::TABLE as u64 } } else { Default::default() }]).collect();
    let texels: Vec<_> = with.iter().map(|w| [if let Fill::Texels(b) = *w { b } else { Default::default() }]).collect();
    let writes: Vec<_> = module.shader.bindings.iter().enumerate().filter(|(n, _)| v.empty || !matches!(with[*n], Fill::None)).map(|(n, b)| {
        let w = vk::WriteDescriptorSet::default().dst_set(set).dst_binding(n as u32).descriptor_type(kind(b)).descriptor_count(1);
        match kind(b) { vk::DescriptorType::UNIFORM_BUFFER => w.buffer_info(&buffers[n]), vk::DescriptorType::UNIFORM_TEXEL_BUFFER | vk::DescriptorType::STORAGE_TEXEL_BUFFER => w.texel_buffer_view(&texels[n]), _ => w.image_info(&images[n]) }
    }).collect();
    unsafe { v.dev.update_descriptor_sets(&writes, &[]); }
}
