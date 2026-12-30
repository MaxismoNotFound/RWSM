//! Metal's formats, by Metal's numbers, as Vulkan's.
use ash::vk::{Format as F, ImageAspectFlags as Aspect};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Class { Float, Int, Uint, Depth }
/// `block`: width and height of a block of pixels, `bytes` its size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format { pub vk: F, pub bytes: u32, pub block: [u32; 2], pub class: Class }
impl Format {
    pub fn aspect(&self) -> Aspect {
        match self.vk { F::D16_UNORM | F::D32_SFLOAT => Aspect::DEPTH, F::S8_UINT => Aspect::STENCIL, F::D32_SFLOAT_S8_UINT | F::D24_UNORM_S8_UINT => Aspect::DEPTH | Aspect::STENCIL, _ => Aspect::COLOR }
    }
    /// What the Mac's program knows of: a stencil can have a depth that it didn't ask for.
    pub fn seen(&self) -> Aspect { if self.class == Class::Depth && self.bytes == 1 { Aspect::STENCIL } else { self.aspect() } }
    pub fn compressed(&self) -> bool { self.block != [1, 1] }
}

pub const A8: u16 = 1;

pub fn format(metal: u16) -> Option<Format> {
    use Class::*;
    let (vk, bytes, class) = match metal {
        A8 => (F::A8_UNORM_KHR, 1, Float),
        10 => (F::R8_UNORM, 1, Float), 11 => (F::R8_SRGB, 1, Float), 12 => (F::R8_SNORM, 1, Float), 13 => (F::R8_UINT, 1, Uint), 14 => (F::R8_SINT, 1, Int),
        20 => (F::R16_UNORM, 2, Float), 22 => (F::R16_SNORM, 2, Float), 23 => (F::R16_UINT, 2, Uint), 24 => (F::R16_SINT, 2, Int), 25 => (F::R16_SFLOAT, 2, Float),
        30 => (F::R8G8_UNORM, 2, Float), 31 => (F::R8G8_SRGB, 2, Float), 32 => (F::R8G8_SNORM, 2, Float), 33 => (F::R8G8_UINT, 2, Uint), 34 => (F::R8G8_SINT, 2, Int),
        40 => (F::R5G6B5_UNORM_PACK16, 2, Float), 43 => (F::A1R5G5B5_UNORM_PACK16, 2, Float),
        53 => (F::R32_UINT, 4, Uint), 54 => (F::R32_SINT, 4, Int), 55 => (F::R32_SFLOAT, 4, Float),
        60 => (F::R16G16_UNORM, 4, Float), 62 => (F::R16G16_SNORM, 4, Float), 63 => (F::R16G16_UINT, 4, Uint), 64 => (F::R16G16_SINT, 4, Int), 65 => (F::R16G16_SFLOAT, 4, Float),
        70 => (F::R8G8B8A8_UNORM, 4, Float), 71 => (F::R8G8B8A8_SRGB, 4, Float), 72 => (F::R8G8B8A8_SNORM, 4, Float), 73 => (F::R8G8B8A8_UINT, 4, Uint), 74 => (F::R8G8B8A8_SINT, 4, Int),
        80 => (F::B8G8R8A8_UNORM, 4, Float), 81 => (F::B8G8R8A8_SRGB, 4, Float),
        90 => (F::A2B10G10R10_UNORM_PACK32, 4, Float), 91 => (F::A2B10G10R10_UINT_PACK32, 4, Uint), 92 => (F::B10G11R11_UFLOAT_PACK32, 4, Float), 93 => (F::E5B9G9R9_UFLOAT_PACK32, 4, Float), 94 => (F::A2R10G10B10_UNORM_PACK32, 4, Float),
        103 => (F::R32G32_UINT, 8, Uint), 104 => (F::R32G32_SINT, 8, Int), 105 => (F::R32G32_SFLOAT, 8, Float),
        110 => (F::R16G16B16A16_UNORM, 8, Float), 112 => (F::R16G16B16A16_SNORM, 8, Float), 113 => (F::R16G16B16A16_UINT, 8, Uint), 114 => (F::R16G16B16A16_SINT, 8, Int), 115 => (F::R16G16B16A16_SFLOAT, 8, Float),
        123 => (F::R32G32B32A32_UINT, 16, Uint), 124 => (F::R32G32B32A32_SINT, 16, Int), 125 => (F::R32G32B32A32_SFLOAT, 16, Float),
        130 => (F::BC1_RGBA_UNORM_BLOCK, 8, Float), 131 => (F::BC1_RGBA_SRGB_BLOCK, 8, Float), 132 => (F::BC2_UNORM_BLOCK, 16, Float), 133 => (F::BC2_SRGB_BLOCK, 16, Float), 134 => (F::BC3_UNORM_BLOCK, 16, Float), 135 => (F::BC3_SRGB_BLOCK, 16, Float),
        140 => (F::BC4_UNORM_BLOCK, 8, Float), 141 => (F::BC4_SNORM_BLOCK, 8, Float), 142 => (F::BC5_UNORM_BLOCK, 16, Float), 143 => (F::BC5_SNORM_BLOCK, 16, Float),
        150 => (F::BC6H_SFLOAT_BLOCK, 16, Float), 151 => (F::BC6H_UFLOAT_BLOCK, 16, Float), 152 => (F::BC7_UNORM_BLOCK, 16, Float), 153 => (F::BC7_SRGB_BLOCK, 16, Float),
        250 => (F::D16_UNORM, 2, Depth), 252 => (F::D32_SFLOAT, 4, Depth), 253 | 261 | 262 => (F::S8_UINT, 1, Depth), 255 => (F::D24_UNORM_S8_UINT, 4, Depth), 260 => (F::D32_SFLOAT_S8_UINT, 8, Depth),
        _ => return None,
    };
    Some(Format { vk, bytes, block: if (130..=153).contains(&metal) { [4, 4] } else { [1, 1] }, class })
}

/// The formats of what a vertex shader reads.
pub fn attribute(metal: u32) -> Option<F> {
    const ALL: [F; 56] = [
        F::UNDEFINED, F::R8G8_UINT, F::R8G8B8_UINT, F::R8G8B8A8_UINT, F::R8G8_SINT, F::R8G8B8_SINT, F::R8G8B8A8_SINT, F::R8G8_UNORM, F::R8G8B8_UNORM, F::R8G8B8A8_UNORM, F::R8G8_SNORM, F::R8G8B8_SNORM, F::R8G8B8A8_SNORM,
        F::R16G16_UINT, F::R16G16B16_UINT, F::R16G16B16A16_UINT, F::R16G16_SINT, F::R16G16B16_SINT, F::R16G16B16A16_SINT, F::R16G16_UNORM, F::R16G16B16_UNORM, F::R16G16B16A16_UNORM, F::R16G16_SNORM, F::R16G16B16_SNORM, F::R16G16B16A16_SNORM,
        F::R16G16_SFLOAT, F::R16G16B16_SFLOAT, F::R16G16B16A16_SFLOAT, F::R32_SFLOAT, F::R32G32_SFLOAT, F::R32G32B32_SFLOAT, F::R32G32B32A32_SFLOAT, F::R32_SINT, F::R32G32_SINT, F::R32G32B32_SINT, F::R32G32B32A32_SINT, F::R32_UINT, F::R32G32_UINT, F::R32G32B32_UINT, F::R32G32B32A32_UINT,
        F::A2B10G10R10_SNORM_PACK32, F::A2B10G10R10_UNORM_PACK32, F::B8G8R8A8_UNORM, F::UNDEFINED, F::UNDEFINED, F::R8_UINT, F::R8_SINT, F::R8_UNORM, F::R8_SNORM, F::R16_UINT, F::R16_SINT, F::R16_UNORM, F::R16_SNORM, F::R16_SFLOAT, F::B10G11R11_UFLOAT_PACK32, F::E5B9G9R9_UFLOAT_PACK32,
    ];
    ALL.get(metal as usize).copied().filter(|f| *f != F::UNDEFINED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_metals_numbers() {
        assert_eq!([80, 115, 131].map(|f| format(f).map(|f| (f.vk, f.bytes, f.compressed()))), [Some((F::B8G8R8A8_UNORM, 4, false)), Some((F::R16G16B16A16_SFLOAT, 8, false)), Some((F::BC1_RGBA_SRGB_BLOCK, 8, true))]);
        assert_eq!([0, 3, 9, 28, 31, 41, 42, 43, 45, 53, 56].map(attribute), [None, Some(F::R8G8B8A8_UINT), Some(F::R8G8B8A8_UNORM), Some(F::R32_SFLOAT), Some(F::R32G32B32A32_SFLOAT), Some(F::A2B10G10R10_UNORM_PACK32), Some(F::B8G8R8A8_UNORM), None, Some(F::R8_UINT), Some(F::R16_SFLOAT), None]);
        assert_eq!(format(260).unwrap().aspect(), Aspect::DEPTH | Aspect::STENCIL);
        assert_eq!(format(0), None);
    }
}
