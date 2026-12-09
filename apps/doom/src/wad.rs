use crate::prelude::*;
use alloc::collections::BTreeMap;
use core::ops::{Deref, DerefMut};
use cyberdeck_sdk::{
    abi::{MEM_CAP_FAST_OR_PSRAM, MEM_CAP_INTERNAL, MEM_CAP_PSRAM},
    fs::File,
    mem,
};

type Result<T> = core::result::Result<T, &'static str>;

pub const SKY_FLAT_NAME: &str = "F_SKY1";

/// Buffer allocated preferentially in external PSRAM (`MEM_CAP_PSRAM`),
/// with automatic fallback to internal 8-bit RAM.
pub struct PsramBuf {
    ptr: *mut u8,
    len: usize,
}

unsafe impl Send for PsramBuf {}
unsafe impl Sync for PsramBuf {}

impl PsramBuf {
    pub fn zeroed(len: usize, fill: u8) -> Self {
        if len == 0 {
            return Self {
                ptr: core::ptr::NonNull::dangling().as_ptr(),
                len: 0,
            };
        }
        unsafe {
            let p = mem::alloc_caps(len, 4, MEM_CAP_PSRAM);
            assert!(!p.is_null(), "PsramBuf OOM ({} B)", len);
            core::ptr::write_bytes(p, fill, len);
            Self { ptr: p, len }
        }
    }

    /// Allocates in fast internal L2 SRAM if >= 110 KB headroom remains, else falls back to 32 MB PSRAM.
    pub fn fast_or_psram(len: usize, fill: u8) -> Self {
        if len == 0 {
            return Self::zeroed(0, fill);
        }
        unsafe {
            let p = mem::alloc_caps(len, 4, MEM_CAP_FAST_OR_PSRAM);
            assert!(!p.is_null(), "fast_or_psram OOM ({} B)", len);
            core::ptr::write_bytes(p, fill, len);
            Self { ptr: p, len }
        }
    }
}

impl Clone for PsramBuf {
    fn clone(&self) -> Self {
        let mut out = Self::zeroed(self.len, 0);
        out.copy_from_slice(self);
        out
    }
}

impl Deref for PsramBuf {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
        }
    }
}

impl DerefMut for PsramBuf {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        if self.len == 0 {
            &mut []
        } else {
            unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
        }
    }
}

impl Drop for PsramBuf {
    fn drop(&mut self) {
        if self.len > 0 && !self.ptr.is_null() {
            unsafe {
                mem::free_raw(self.ptr);
            }
        }
    }
}

/// 16-bit depth/index buffer allocated directly in 32 MB PSRAM (`MEM_CAP_PSRAM`).
pub struct PsramU16 {
    ptr: *mut u16,
    len: usize,
}

unsafe impl Send for PsramU16 {}
unsafe impl Sync for PsramU16 {}

impl PsramU16 {
    pub fn fast_or_psram(len: usize, fill: u16) -> Self {
        if len == 0 {
            return Self {
                ptr: core::ptr::NonNull::dangling().as_ptr(),
                len: 0,
            };
        }
        let bytes = len * core::mem::size_of::<u16>();
        unsafe {
            let p = mem::alloc_caps(bytes, 4, MEM_CAP_FAST_OR_PSRAM) as *mut u16;
            assert!(!p.is_null(), "PsramU16 OOM ({} B)", bytes);
            let slice = core::slice::from_raw_parts_mut(p, len);
            slice.fill(fill);
            Self { ptr: p, len }
        }
    }
}

impl Deref for PsramU16 {
    type Target = [u16];
    #[inline]
    fn deref(&self) -> &[u16] {
        if self.len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
        }
    }
}

impl DerefMut for PsramU16 {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u16] {
        if self.len == 0 {
            &mut []
        } else {
            unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
        }
    }
}

impl Drop for PsramU16 {
    fn drop(&mut self) {
        if self.len > 0 && !self.ptr.is_null() {
            unsafe {
                mem::free_raw(self.ptr as *mut u8);
            }
        }
    }
}

/// Growable typed vector allocated preferentially in 32 MB external PSRAM (`MEM_CAP_PSRAM`).
pub struct PsramVec<T: Copy> {
    ptr: *mut T,
    len: usize,
    cap: usize,
}

unsafe impl<T: Copy + Send> Send for PsramVec<T> {}
unsafe impl<T: Copy + Sync> Sync for PsramVec<T> {}

impl<T: Copy> PsramVec<T> {
    pub const fn new() -> Self {
        Self {
            ptr: core::ptr::NonNull::dangling().as_ptr(),
            len: 0,
            cap: 0,
        }
    }

    pub fn with_capacity(cap: usize) -> Self {
        assert!(core::mem::align_of::<T>() <= core::mem::size_of::<usize>());
        let elem_sz = core::mem::size_of::<T>();
        if cap == 0 || elem_sz == 0 {
            return Self::new();
        }
        let bytes = cap.checked_mul(elem_sz).expect("PsramVec size overflow");
        unsafe {
            let p = mem::alloc_caps(bytes, 4, MEM_CAP_PSRAM) as *mut T;
            assert!(!p.is_null(), "PsramVec OOM ({} B)", bytes);
            Self {
                ptr: p,
                len: 0,
                cap,
            }
        }
    }

    pub fn from_slice(src: &[T]) -> Self {
        let mut out = Self::with_capacity(src.len());
        if !src.is_empty() {
            unsafe {
                core::ptr::copy_nonoverlapping(src.as_ptr(), out.ptr, src.len());
            }
            out.len = src.len();
        }
        out
    }

    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
    }

    #[inline]
    pub fn push(&mut self, val: T) {
        if self.len == self.cap {
            self.grow();
        }
        unsafe {
            self.ptr.add(self.len).write(val);
        }
        self.len += 1;
    }

    #[cold]
    fn grow(&mut self) {
        assert!(core::mem::align_of::<T>() <= core::mem::size_of::<usize>());
        let elem_sz = core::mem::size_of::<T>();
        if elem_sz == 0 {
            self.cap = usize::MAX;
            return;
        }
        let new_cap = if self.cap == 0 {
            64
        } else {
            self.cap.saturating_mul(2)
        };
        let bytes = new_cap.checked_mul(elem_sz).expect("PsramVec grow overflow");
        unsafe {
            let p = if self.cap == 0 {
                mem::alloc_caps(bytes, 4, MEM_CAP_PSRAM) as *mut T
            } else {
                mem::realloc_caps(self.ptr as *mut u8, bytes, MEM_CAP_PSRAM) as *mut T
            };
            assert!(!p.is_null(), "PsramVec realloc OOM ({} B)", bytes);
            self.ptr = p;
            self.cap = new_cap;
        }
    }
}

impl<T: Copy> Default for PsramVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy> Deref for PsramVec<T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        if self.len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
        }
    }
}

impl<T: Copy> DerefMut for PsramVec<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        if self.len == 0 {
            &mut []
        } else {
            unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
        }
    }
}

impl<'a, T: Copy> IntoIterator for &'a PsramVec<T> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T: Copy> IntoIterator for &'a mut PsramVec<T> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<T: Copy> Drop for PsramVec<T> {
    fn drop(&mut self) {
        if self.cap > 0 && !self.ptr.is_null() {
            unsafe {
                mem::free_raw(self.ptr as *mut u8);
            }
        }
    }
}

#[derive(Clone)]
pub struct WallTexture {
    pub width: usize,
    pub height: usize,
    pub world_width: f32,
    pub world_height: f32,
    /// Column-major pixels: `columns[x * height + y]` (palette index `0..255`)
    pub columns: PsramBuf,
    /// Packed column-major opacity mask (`1` = opaque texel), empty when 100% solid
    pub opaque: PsramBuf,
    pub has_transparency: bool,
}

impl WallTexture {
    #[inline]
    pub fn is_opaque(&self, idx: usize) -> bool {
        if !self.has_transparency {
            true
        } else {
            (self.opaque[idx >> 3] & (1u8 << (idx & 7))) != 0
        }
    }
}

#[derive(Clone, Copy)]
pub struct Vertex {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy)]
pub struct Linedef {
    pub v1: usize,
    pub v2: usize,
    pub flags: u16,
    pub special: u16,
    pub tag: u16,
    pub right_side: Option<usize>,
    pub left_side: Option<usize>,
}

#[derive(Clone, Copy)]
pub struct Sidedef {
    pub x_offset: f32,
    pub y_offset: f32,
    pub upper_tex: Option<usize>,
    pub lower_tex: Option<usize>,
    pub mid_tex: Option<usize>,
    pub sector: usize,
}

#[derive(Clone, Copy)]
pub struct Seg {
    pub v1: usize,
    pub v2: usize,
    pub linedef: usize,
    pub direction: u16,
    pub offset: f32,
}

#[derive(Clone, Copy)]
pub struct Subsector {
    pub num_segs: usize,
    pub first_seg: usize,
}

#[derive(Clone, Copy)]
pub struct BspNode {
    pub x: f32,
    pub y: f32,
    pub dx: f32,
    pub dy: f32,
    /// `[top, bottom, left, right]`
    pub bbox_right: [f32; 4],
    pub bbox_left: [f32; 4],
    pub right_child: u16,
    pub left_child: u16,
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub struct SectorDef {
    pub floor_h: f32,
    pub ceil_h: f32,
    pub floor_flat: Option<usize>,
    pub ceil_flat: Option<usize>,
    pub ceil_is_sky: bool,
    pub light: i16,
    pub special: u16,
    pub tag: u16,
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub struct ThingDef {
    pub x: f32,
    pub y: f32,
    pub angle_deg: f32,
    pub thing_type: u16,
    pub flags: u16,
}

pub struct MapData {
    pub name: String,
    pub things: PsramVec<ThingDef>,
    pub vertexes: PsramVec<Vertex>,
    pub linedefs: PsramVec<Linedef>,
    pub sidedefs: PsramVec<Sidedef>,
    pub segs: PsramVec<Seg>,
    pub subsectors: PsramVec<Subsector>,
    pub nodes: PsramVec<BspNode>,
    pub sectors: PsramVec<SectorDef>,
    pub textures: Vec<WallTexture>,
    pub flats: Vec<PsramBuf>,
    pub sky_tex: usize,
}

impl MapData {
    /// Zero-footprint placeholder used while freeing the old map before loading the next map
    pub fn empty() -> Self {
        Self {
            name: String::new(),
            things: PsramVec::new(),
            vertexes: PsramVec::new(),
            linedefs: PsramVec::new(),
            sidedefs: PsramVec::new(),
            segs: PsramVec::new(),
            subsectors: PsramVec::new(),
            nodes: PsramVec::new(),
            sectors: PsramVec::new(),
            textures: Vec::new(),
            flats: Vec::new(),
            sky_tex: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct LumpEntry {
    name: [u8; 8],
    offset: u32,
    size: u32,
}

#[derive(Clone, Copy)]
struct RawTexPatch {
    origin_x: i16,
    origin_y: i16,
    patch_idx: u16,
}

#[derive(Clone)]
struct RawTexDef {
    width: u16,
    height: u16,
    patches: Vec<RawTexPatch>,
}

#[allow(dead_code)]
pub struct WadArchive {
    pub source_label: String,
    pub is_demo: bool,
    file_path: String,
    lumps: PsramVec<LumpEntry>,
    pub map_names: Vec<String>,
    /// Pre-shifted `RGB666` base palette (`[r & 0xFC, g & 0xFC, b & 0xFC]`)
    pub rgb666_pal: Box<[[u8; 3]; 256]>,
    /// Full 14-palette `PLAYPAL` set (`14 * 768 = 10752 B` stored directly in PSRAM)
    playpals: PsramBuf,
    /// 32 brightness levels (`32 * 256 = 8192 B` stored in PSRAM)
    colormaps: PsramBuf,
    pnames: Vec<[u8; 8]>,
    tex_defs: BTreeMap<[u8; 8], RawTexDef>,
    flat_lumps: BTreeMap<[u8; 8], usize>,
}

#[inline]
fn read_i16(b: &[u8], o: usize) -> i16 {
    i16::from_le_bytes([b[o], b[o + 1]])
}

#[inline]
fn read_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

#[inline]
fn read_i32(b: &[u8], o: usize) -> i32 {
    i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

#[inline]
fn norm_key8(slice: &[u8]) -> [u8; 8] {
    let mut out = [0u8; 8];
    let n = slice.len().min(8);
    for i in 0..n {
        let c = slice[i];
        if c == 0 {
            break;
        }
        out[i] = c.to_ascii_uppercase();
    }
    // Trim trailing spaces
    for i in (0..8).rev() {
        if out[i] == b' ' {
            out[i] = 0;
        } else if out[i] != 0 {
            break;
        }
    }
    out
}

#[inline]
fn key8_to_string(k: &[u8; 8]) -> String {
    let end = k.iter().position(|&c| c == 0).unwrap_or(8);
    String::from_utf8_lossy(&k[..end]).into_owned()
}

fn is_map_marker_at(lumps: &[LumpEntry], idx: usize) -> bool {
    if idx + 8 >= lumps.len() {
        return false;
    }
    lumps[idx + 1].name == norm_key8(b"THINGS")
        && lumps[idx + 2].name == norm_key8(b"LINEDEFS")
        && lumps[idx + 3].name == norm_key8(b"SIDEDEFS")
        && lumps[idx + 4].name == norm_key8(b"VERTEXES")
        && lumps[idx + 5].name == norm_key8(b"SEGS")
        && lumps[idx + 6].name == norm_key8(b"SSECTORS")
        && lumps[idx + 7].name == norm_key8(b"NODES")
        && lumps[idx + 8].name == norm_key8(b"SECTORS")
}

fn read_lump_vec(file: &mut File, lumps: &[LumpEntry], idx: usize) -> Result<PsramBuf> {
    let l = lumps[idx];
    let mut buf = PsramBuf::zeroed(l.size as usize, 0);
    if l.size > 0 {
        file.seek_start(l.offset as u64).map_err(|_| "seek err")?;
        file.read_exact(&mut buf).map_err(|_| "read err")?;
    }
    Ok(buf)
}

impl WadArchive {
    #[inline]
    pub fn colormap(&self, idx: usize) -> &[u8; 256] {
        let base = idx.min(31) * 256;
        self.colormaps[base..base + 256].try_into().unwrap()
    }

    #[inline]
    fn sub_palette(&self, idx: usize) -> &[[u8; 3]; 256] {
        let base = idx.min(13) * 768;
        assert!(base + 768 <= self.playpals.len());
        unsafe { &*(self.playpals.as_ptr().add(base) as *const [[u8; 3]; 256]) }
    }

    #[inline]
    pub fn active_palette(&self, pain_tint: u8, pickup_tint: u8) -> (usize, &[[u8; 3]; 256]) {
        if pain_tint > 0 {
            let idx = (pain_tint as usize).clamp(1, 8);
            (idx, self.sub_palette(idx))
        } else if pickup_tint > 0 {
            let idx = 8 + (pickup_tint as usize).clamp(1, 4);
            (idx, self.sub_palette(idx))
        } else {
            (0, &self.rgb666_pal)
        }
    }

    #[inline(never)]
    pub fn load_from_file(path: &str) -> Result<Self> {
        let mut file = File::open(path).map_err(|_| "failed to open WAD")?;
        let mut hdr = [0u8; 12];
        file.read_exact(&mut hdr).map_err(|_| "WAD header read err")?;
        let magic = &hdr[0..4];
        if magic != b"IWAD" && magic != b"PWAD" {
            return Err("Invalid WAD header");
        }
        let num_lumps = read_i32(&hdr, 4).clamp(0, 16384) as usize;
        let dir_ofs = read_i32(&hdr, 8).max(0) as u64;

        file.seek_start(dir_ofs).map_err(|_| "WAD dir seek err")?;
        let mut dir_bytes = PsramBuf::zeroed(num_lumps * 16, 0);
        file.read_exact(&mut dir_bytes).map_err(|_| "WAD dir read err")?;

        let mut lumps = PsramVec::with_capacity(num_lumps);
        for c in dir_bytes.chunks_exact(16) {
            lumps.push(LumpEntry {
                offset: read_i32(c, 0).max(0) as u32,
                size: read_i32(c, 4).max(0) as u32,
                name: norm_key8(&c[8..16]),
            });
        }
        drop(dir_bytes);

        let (rgb666_pal, playpals) = Self::parse_playpal(&mut file, &lumps);
        let colormaps = Self::parse_colormaps(&mut file, &lumps, &rgb666_pal);
        let pnames = Self::parse_pnames(&mut file, &lumps);
        let tex_defs = Self::parse_textures(&mut file, &lumps);
        let flat_lumps = Self::index_flats(&lumps);

        let mut map_names = Vec::new();
        for i in 0..lumps.len() {
            if is_map_marker_at(&lumps, i) {
                map_names.push(key8_to_string(&lumps[i].name));
            }
        }
        if map_names.is_empty() {
            return Err("No BSP maps found in WAD");
        }

        let short = path.rsplit('/').next().unwrap_or(path).to_string();
        Ok(Self {
            source_label: short,
            is_demo: false,
            file_path: path.to_string(),
            lumps,
            map_names,
            rgb666_pal,
            playpals,
            colormaps,
            pnames,
            tex_defs,
            flat_lumps,
        })
    }

    #[inline(never)]
    pub fn builtin_demo() -> Self {
        let (rgb666_pal, colormaps) = Self::generate_demo_palette();
        let playpals = Self::synthesize_tint_palettes(&rgb666_pal);
        Self {
            source_label: String::from("CYBER-DEMO"),
            is_demo: true,
            file_path: String::new(),
            lumps: PsramVec::new(),
            map_names: vec![String::from("E1M1")],
            rgb666_pal,
            playpals,
            colormaps,
            pnames: Vec::new(),
            tex_defs: BTreeMap::new(),
            flat_lumps: BTreeMap::new(),
        }
    }

    fn find_lump(lumps: &[LumpEntry], name: &[u8; 8]) -> Option<usize> {
        lumps.iter().rposition(|l| &l.name == name)
    }

    pub fn open_wad_file(&self) -> Option<File> {
        if self.is_demo || self.file_path.is_empty() {
            None
        } else {
            File::open(&self.file_path).ok()
        }
    }

    pub fn read_lump_by_name(&self, file: &mut File, raw_name: &[u8]) -> Option<PsramBuf> {
        let key = norm_key8(raw_name);
        let idx = Self::find_lump(&self.lumps, &key)?;
        read_lump_vec(file, &self.lumps, idx).ok()
    }

    /// Finds a sprite frame inside `S_START..S_END` matching 4-char prefix + frame letter (`'A'..'Z'`).
    /// Prefers omni (`0`) or front (`1`) angles; supports mirrored pairs like `POSSA2A8`.
    pub fn read_sprite_frame(
        &self,
        file: &mut File,
        prefix4: &[u8; 4],
        frame: u8,
    ) -> Option<(PsramBuf, bool)> {
        let s_start = norm_key8(b"S_START");
        let ss_start = norm_key8(b"SS_START");
        let s_end = norm_key8(b"S_END");
        let ss_end = norm_key8(b"SS_END");

        let mut in_sprites = false;
        let mut best: Option<(usize, bool, u8)> = None; // (lump_idx, mirror_x, priority)

        for (i, l) in self.lumps.iter().enumerate() {
            if l.name == s_start || l.name == ss_start {
                in_sprites = true;
                continue;
            }
            if l.name == s_end || l.name == ss_end {
                in_sprites = false;
                continue;
            }
            if !in_sprites || l.size < 8 || l.name[0..4] != prefix4[..] {
                continue;
            }
            let cand = if l.name[4] == frame {
                let rot = l.name[5];
                let prio = match rot {
                    b'0' | b'1' => 3,
                    b'2' | b'8' => 2,
                    _ => 1,
                };
                Some((i, false, prio))
            } else if l.name[6] == frame {
                let rot = l.name[7];
                let prio = match rot {
                    b'0' | b'1' => 3,
                    b'2' | b'8' => 2,
                    _ => 1,
                };
                Some((i, true, prio))
            } else {
                None
            };

            if let Some((idx, mir, prio)) = cand {
                if best.map_or(true, |b| prio > b.2) {
                    best = Some((idx, mir, prio));
                    if prio == 3 {
                        break;
                    }
                }
            }
        }

        let (idx, mirror, _) = best?;
        let bytes = read_lump_vec(file, &self.lumps, idx).ok()?;
        Some((bytes, mirror))
    }

    #[inline(never)]
    fn synthesize_tint_palettes(base: &[[u8; 3]; 256]) -> PsramBuf {
        let mut all = PsramBuf::zeroed(14 * 768, 0);
        for i in 0..256 {
            let o = i * 3;
            all[o] = base[i][0];
            all[o + 1] = base[i][1];
            all[o + 2] = base[i][2];
        }
        // Palettes 1..=8: graduated full-screen red pain tint
        for step in 1..=8usize {
            let alpha = (step as u32) * 28; // ~11% .. 88%
            let inv = 256 - alpha;
            let p_ofs = step * 768;
            for i in 0..256 {
                let r = ((base[i][0] as u32 * inv + 255 * alpha) >> 8).min(255) as u8;
                let g = ((base[i][1] as u32 * inv) >> 8).min(255) as u8;
                let b = ((base[i][2] as u32 * inv) >> 8).min(255) as u8;
                let o = p_ofs + i * 3;
                all[o] = r & 0xFC;
                all[o + 1] = g & 0xFC;
                all[o + 2] = b & 0xFC;
            }
        }
        // Palettes 9..=12: graduated full-screen gold pickup tint
        for step in 1..=4usize {
            let alpha = (step as u32) * 32; // ~12% .. 50%
            let inv = 256 - alpha;
            let p_ofs = (8 + step) * 768;
            for i in 0..256 {
                let r = ((base[i][0] as u32 * inv + 215 * alpha) >> 8).min(255) as u8;
                let g = ((base[i][1] as u32 * inv + 186 * alpha) >> 8).min(255) as u8;
                let b = ((base[i][2] as u32 * inv + 69 * alpha) >> 8).min(255) as u8;
                let o = p_ofs + i * 3;
                all[o] = r & 0xFC;
                all[o + 1] = g & 0xFC;
                all[o + 2] = b & 0xFC;
            }
        }
        // Palette 13: radiation green tint
        let p_ofs = 13 * 768;
        for i in 0..256 {
            let r = ((base[i][0] as u32 * 224) >> 8).min(255) as u8;
            let g = ((base[i][1] as u32 * 224 + 216 * 32) >> 8).min(255) as u8;
            let b = ((base[i][2] as u32 * 224) >> 8).min(255) as u8;
            let o = p_ofs + i * 3;
            all[o] = r & 0xFC;
            all[o + 1] = g & 0xFC;
            all[o + 2] = b & 0xFC;
        }
        all
    }

    #[inline(never)]
    fn parse_playpal(file: &mut File, lumps: &[LumpEntry]) -> (Box<[[u8; 3]; 256]>, PsramBuf) {
        let mut pal: Box<[[u8; 3]; 256]> = vec![[0u8; 3]; 256]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        let key = norm_key8(b"PLAYPAL");
        if let Some(idx) = Self::find_lump(lumps, &key) {
            let avail_pals = ((lumps[idx].size as usize) / 768).min(14);
            if avail_pals >= 1 {
                let mut b = PsramBuf::zeroed(avail_pals * 768, 0);
                if file.seek_start(lumps[idx].offset as u64).is_ok()
                    && file.read_exact(&mut b).is_ok()
                {
                    for i in 0..256 {
                        let r = ((b[i * 3] as u32 * 286) >> 8).min(255) as u8;
                        let g = ((b[i * 3 + 1] as u32 * 286) >> 8).min(255) as u8;
                        let bl = ((b[i * 3 + 2] as u32 * 286) >> 8).min(255) as u8;
                        pal[i] = [r & 0xFC, g & 0xFC, bl & 0xFC];
                    }
                    let mut all = Self::synthesize_tint_palettes(&pal);
                    for p in 1..avail_pals {
                        let base_ofs = p * 768;
                        for i in 0..256 {
                            let o = base_ofs + i * 3;
                            let r = ((b[o] as u32 * 286) >> 8).min(255) as u8;
                            let g = ((b[o + 1] as u32 * 286) >> 8).min(255) as u8;
                            let bl = ((b[o + 2] as u32 * 286) >> 8).min(255) as u8;
                            all[o] = r & 0xFC;
                            all[o + 1] = g & 0xFC;
                            all[o + 2] = bl & 0xFC;
                        }
                    }
                    return (pal, all);
                }
            }
        }
        let demo_pal = Self::generate_demo_palette().0;
        let all = Self::synthesize_tint_palettes(&demo_pal);
        (demo_pal, all)
    }

    fn parse_colormaps(
        file: &mut File,
        lumps: &[LumpEntry],
        pal: &[[u8; 3]; 256],
    ) -> PsramBuf {
        let key = norm_key8(b"COLORMAP");
        if let Some(idx) = Self::find_lump(lumps, &key) {
            if lumps[idx].size >= 32 * 256 {
                let mut b = PsramBuf::zeroed(32 * 256, 0);
                if file.seek_start(lumps[idx].offset as u64).is_ok()
                    && file.read_exact(&mut b).is_ok()
                {
                    return b;
                }
            }
        }
        Self::build_fallback_colormaps(pal)
    }

    #[inline(never)]
    fn generate_demo_palette() -> (Box<[[u8; 3]; 256]>, PsramBuf) {
        let mut pal: Box<[[u8; 3]; 256]> = vec![[0u8; 3]; 256]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        for i in 0..256usize {
            let (r, g, b) = match i / 32 {
                0 => {
                    let v = (i * 8) as u8;
                    (v, v, v)
                }
                1 => {
                    let v = ((i - 32) * 8) as u8;
                    (v, (v as u16 * 3 / 4) as u8, v / 2)
                }
                2 => {
                    let v = ((i - 64) * 8) as u8;
                    (v / 3, (v as u16 * 3 / 4) as u8, v)
                }
                3 => {
                    let v = ((i - 96) * 8) as u8;
                    (v, v / 4, v / 5)
                }
                4 => {
                    let v = ((i - 128) * 8) as u8;
                    (v / 4, v, v / 3)
                }
                5 => {
                    let v = ((i - 160) * 8) as u8;
                    (v, (v as u16 * 5 / 6) as u8, v / 5)
                }
                6 => {
                    let v = ((i - 192) * 8) as u8;
                    ((v as u16 * 2 / 3) as u8, v / 2, v / 3)
                }
                _ => {
                    let v = ((i - 224) * 8) as u8;
                    (v, v / 2, v)
                }
            };
            pal[i] = [r & 0xFC, g & 0xFC, b & 0xFC];
        }
        let maps = Self::build_fallback_colormaps(&pal);
        (pal, maps)
    }

    fn build_fallback_colormaps(_pal: &[[u8; 3]; 256]) -> PsramBuf {
        let mut maps = PsramBuf::zeroed(32 * 256, 0);
        for lvl in 0..32usize {
            let factor = 32 - lvl;
            for idx in 0..256usize {
                let bank = idx & !31;
                let step = ((idx & 31) * factor) / 32;
                maps[lvl * 256 + idx] = (bank + step) as u8;
            }
        }
        maps
    }

    fn parse_pnames(file: &mut File, lumps: &[LumpEntry]) -> Vec<[u8; 8]> {
        let mut out = Vec::new();
        let key = norm_key8(b"PNAMES");
        if let Some(idx) = Self::find_lump(lumps, &key) {
            if let Ok(b) = read_lump_vec(file, lumps, idx) {
                if b.len() >= 4 {
                    let count = read_i32(&b, 0).max(0) as usize;
                    for i in 0..count {
                        let pos = 4 + i * 8;
                        if pos + 8 <= b.len() {
                            out.push(norm_key8(&b[pos..pos + 8]));
                        }
                    }
                }
            }
        }
        out
    }

    fn parse_textures(file: &mut File, lumps: &[LumpEntry]) -> BTreeMap<[u8; 8], RawTexDef> {
        let mut map = BTreeMap::new();
        for lump_name in [b"TEXTURE1", b"TEXTURE2"] {
            let key = norm_key8(lump_name);
            let Some(idx) = Self::find_lump(lumps, &key) else {
                continue;
            };
            let Ok(b) = read_lump_vec(file, lumps, idx) else {
                continue;
            };
            if b.len() < 4 {
                continue;
            }
            let num = read_i32(&b, 0).max(0) as usize;
            for i in 0..num {
                let ptr_ofs = 4 + i * 4;
                if ptr_ofs + 4 > b.len() {
                    break;
                }
                let ofs = read_i32(&b, ptr_ofs).max(0) as usize;
                if ofs + 22 > b.len() {
                    continue;
                }
                let name = norm_key8(&b[ofs..ofs + 8]);
                let width = read_i16(&b, ofs + 12).max(1) as u16;
                let height = read_i16(&b, ofs + 14).max(1) as u16;
                let patch_cnt = read_i16(&b, ofs + 20).max(0) as usize;
                let mut patches = Vec::with_capacity(patch_cnt);
                for p in 0..patch_cnt {
                    let p_ofs = ofs + 22 + p * 10;
                    if p_ofs + 10 > b.len() {
                        break;
                    }
                    patches.push(RawTexPatch {
                        origin_x: read_i16(&b, p_ofs),
                        origin_y: read_i16(&b, p_ofs + 2),
                        patch_idx: read_i16(&b, p_ofs + 4).max(0) as u16,
                    });
                }
                map.insert(
                    name,
                    RawTexDef {
                        width,
                        height,
                        patches,
                    },
                );
            }
        }
        map
    }

    fn index_flats(lumps: &[LumpEntry]) -> BTreeMap<[u8; 8], usize> {
        let mut out = BTreeMap::new();
        let mut in_flats = false;
        let f_start = norm_key8(b"F_START");
        let ff_start = norm_key8(b"FF_START");
        let f_end = norm_key8(b"F_END");
        let ff_end = norm_key8(b"FF_END");

        for (i, l) in lumps.iter().enumerate() {
            if l.name == f_start || l.name == ff_start {
                in_flats = true;
                continue;
            }
            if l.name == f_end || l.name == ff_end {
                in_flats = false;
                continue;
            }
            if in_flats && l.size == 4096 && l.name[0] != 0 {
                out.insert(l.name, i);
            }
        }
        out
    }

    /// Streams patch lumps on demand and auto-scales large textures so internal SRAM never OOMs
    fn compose_wall_texture(&self, file: &mut File, name: &[u8; 8]) -> WallTexture {
        let Some(def) = self.tex_defs.get(name) else {
            return Self::checker_texture(64, 64, 48, 22);
        };
        let orig_w = def.width as usize;
        let orig_h = def.height as usize;

        let free_psram = mem::free_size(MEM_CAP_PSRAM);
        let has_psram = free_psram > 512 * 1024;
        if !has_psram {
            let free_sram = mem::free_size(MEM_CAP_INTERNAL);
            if free_sram < 140 * 1024 {
                let mut t = Self::checker_texture(16, 16, 52, 28);
                t.world_width = orig_w as f32;
                t.world_height = orig_h as f32;
                return t;
            }
        }

        // Full 1:1 resolution when 32MB PSRAM is available; compact cache when running SRAM-only
        let shift_x = if has_psram {
            0
        } else if orig_w >= 256 {
            2
        } else if orig_w > 64 {
            1
        } else {
            0
        };
        let shift_y = if !has_psram && orig_h > 64 { 1 } else { 0 };
        let w = (orig_w >> shift_x).max(1);
        let h = (orig_h >> shift_y).max(1);
        let total_px = w * h;
        let mut columns = PsramBuf::zeroed(total_px, 0);
        let mut opaque = PsramBuf::zeroed((total_px + 7) / 8, 0);

        for patch in &def.patches {
            let Some(pname) = self.pnames.get(patch.patch_idx as usize) else {
                continue;
            };
            let Some(lump_idx) = Self::find_lump(&self.lumps, pname) else {
                continue;
            };
            let Ok(pb) = read_lump_vec(file, &self.lumps, lump_idx) else {
                continue;
            };
            if pb.len() < 8 {
                continue;
            }
            let pw = read_u16(&pb, 0) as usize;
            if pb.len() < 8 + pw * 4 {
                continue;
            }

            for px in 0..pw {
                let world_x = (patch.origin_x as i32) + (px as i32);
                if world_x < 0 || world_x >= (orig_w as i32) {
                    continue;
                }
                if (world_x & ((1 << shift_x) - 1)) != 0 {
                    continue;
                }
                let dst_x = ((world_x as usize) >> shift_x).min(w - 1);
                let col_ofs = read_i32(&pb, 8 + px * 4).max(0) as usize;
                let mut cursor = col_ofs;
                let dst_col_base = dst_x * h;

                while cursor < pb.len() {
                    let topdelta = pb[cursor];
                    if topdelta == 0xFF {
                        break;
                    }
                    if cursor + 4 > pb.len() {
                        break;
                    }
                    let len = pb[cursor + 1] as usize;
                    let data_start = cursor + 3;
                    if data_start + len > pb.len() {
                        break;
                    }
                    for py in 0..len {
                        let world_y = (patch.origin_y as i32) + (topdelta as i32) + (py as i32);
                        if world_y >= 0 && (world_y as usize) < orig_h {
                            let dst_y = (world_y as usize) >> shift_y;
                            if dst_y < h {
                                let idx = dst_col_base + dst_y;
                                columns[idx] = pb[data_start + py];
                                opaque[idx >> 3] |= 1u8 << (idx & 7);
                            }
                        }
                    }
                    cursor = data_start + len + 1;
                }
            }
        }

        let full_bytes = total_px >> 3;
        let rem_bits = total_px & 7;
        let mut all_opaque = opaque[..full_bytes].iter().all(|&b| b == 0xFF);
        if all_opaque && rem_bits != 0 {
            let mask = (1u8 << rem_bits) - 1;
            all_opaque = (opaque[full_bytes] & mask) == mask;
        }
        if all_opaque {
            opaque = PsramBuf::zeroed(0, 0);
        }

        WallTexture {
            width: w,
            height: h,
            world_width: orig_w as f32,
            world_height: orig_h as f32,
            columns,
            opaque,
            has_transparency: !all_opaque,
        }
    }

    fn checker_texture(w: usize, h: usize, c1: u8, c2: u8) -> WallTexture {
        let mut columns = PsramBuf::zeroed(w * h, 0);
        for x in 0..w {
            for y in 0..h {
                let mortar = (y % 16 == 0) || ((x + (y / 16) * 16) % 32 == 0);
                columns[x * h + y] = if mortar { c2 } else { c1 };
            }
        }
        WallTexture {
            width: w,
            height: h,
            world_width: w as f32,
            world_height: h as f32,
            columns,
            opaque: PsramBuf::zeroed(0, 0),
            has_transparency: false,
        }
    }

    #[inline(never)]
    pub fn load_map(&self, map_idx: usize) -> Result<MapData> {
        if self.is_demo {
            return Ok(Self::build_demo_map());
        }
        let mut file = File::open(&self.file_path).map_err(|_| "reopen WAD failed")?;

        let target_name = self
            .map_names
            .get(map_idx)
            .cloned()
            .unwrap_or_else(|| self.map_names[0].clone());
        let target_key = norm_key8(target_name.as_bytes());

        let marker = self
            .lumps
            .iter()
            .enumerate()
            .find(|(i, l)| l.name == target_key && is_map_marker_at(&self.lumps, *i))
            .map(|(i, _)| i)
            .ok_or("Map not found")?;

        let b_things = read_lump_vec(&mut file, &self.lumps, marker + 1)?;
        let b_lines = read_lump_vec(&mut file, &self.lumps, marker + 2)?;
        let b_sides = read_lump_vec(&mut file, &self.lumps, marker + 3)?;
        let b_verts = read_lump_vec(&mut file, &self.lumps, marker + 4)?;
        let b_segs = read_lump_vec(&mut file, &self.lumps, marker + 5)?;
        let b_ssecs = read_lump_vec(&mut file, &self.lumps, marker + 6)?;
        let b_nodes = read_lump_vec(&mut file, &self.lumps, marker + 7)?;
        let b_secs = read_lump_vec(&mut file, &self.lumps, marker + 8)?;

        let mut things = PsramVec::with_capacity(b_things.len() / 10);
        for c in b_things.chunks_exact(10) {
            things.push(ThingDef {
                x: read_i16(c, 0) as f32,
                y: read_i16(c, 2) as f32,
                angle_deg: read_u16(c, 4) as f32,
                thing_type: read_u16(c, 6),
                flags: read_u16(c, 8),
            });
        }
        drop(b_things);

        let mut vertexes = PsramVec::with_capacity(b_verts.len() / 4);
        for c in b_verts.chunks_exact(4) {
            vertexes.push(Vertex {
                x: read_i16(c, 0) as f32,
                y: read_i16(c, 2) as f32,
            });
        }
        drop(b_verts);

        let mut flats: Vec<PsramBuf> = Vec::new();
        let mut flat_cache: BTreeMap<[u8; 8], usize> = BTreeMap::new();
        let sky_key = norm_key8(SKY_FLAT_NAME.as_bytes());

        let mut get_flat = |file_ref: &mut File, key: [u8; 8]| -> Option<usize> {
            if key[0] == 0 || (key[0] == b'-' && key[1] == 0) {
                return None;
            }
            if let Some(&id) = flat_cache.get(&key) {
                return Some(id);
            }
            let free_psram = mem::free_size(MEM_CAP_PSRAM);
            let free_sram = mem::free_size(MEM_CAP_INTERNAL);
            if free_psram < 256 * 1024 && free_sram < 150 * 1024 && !flats.is_empty() {
                return Some(0);
            }
            let mut arr = PsramBuf::zeroed(4096, 16);
            if let Some(&lump_idx) = self.flat_lumps.get(&key) {
                if self.lumps[lump_idx].size >= 4096
                    && file_ref
                        .seek_start(self.lumps[lump_idx].offset as u64)
                        .is_ok()
                {
                    let _ = file_ref.read_exact(&mut arr);
                }
            }
            let id = flats.len();
            flats.push(arr);
            flat_cache.insert(key, id);
            Some(id)
        };

        let mut sectors = PsramVec::with_capacity(b_secs.len() / 26);
        for c in b_secs.chunks_exact(26) {
            let floor_key = norm_key8(&c[4..12]);
            let ceil_key = norm_key8(&c[12..20]);
            let ceil_is_sky = ceil_key == sky_key;
            sectors.push(SectorDef {
                floor_h: read_i16(c, 0) as f32,
                ceil_h: read_i16(c, 2) as f32,
                floor_flat: get_flat(&mut file, floor_key),
                ceil_flat: if ceil_is_sky {
                    None
                } else {
                    get_flat(&mut file, ceil_key)
                },
                ceil_is_sky,
                light: read_i16(c, 20),
                special: read_u16(c, 22),
                tag: read_u16(c, 24),
            });
        }
        drop(b_secs);

        let mut textures: Vec<WallTexture> = Vec::new();
        let mut tex_cache: BTreeMap<[u8; 8], usize> = BTreeMap::new();
        let mut get_tex = |file_ref: &mut File, raw_name: &[u8]| -> Option<usize> {
            let key = norm_key8(raw_name);
            if key[0] == 0 || (key[0] == b'-' && key[1] == 0) {
                return None;
            }
            if let Some(&id) = tex_cache.get(&key) {
                return Some(id);
            }
            let tex = self.compose_wall_texture(file_ref, &key);
            let id = textures.len();
            textures.push(tex);
            tex_cache.insert(key, id);
            Some(id)
        };

        let sky_name: &[u8] = if target_name.starts_with("E2") {
            b"SKY2"
        } else if target_name.starts_with("E3") {
            b"SKY3"
        } else {
            b"SKY1"
        };
        let sky_tex = get_tex(&mut file, sky_name).unwrap_or(0);

        let mut sidedefs = PsramVec::with_capacity(b_sides.len() / 30);
        for c in b_sides.chunks_exact(30) {
            let sec = (read_u16(c, 28) as usize).min(sectors.len().saturating_sub(1));
            sidedefs.push(Sidedef {
                x_offset: read_i16(c, 0) as f32,
                y_offset: read_i16(c, 2) as f32,
                upper_tex: get_tex(&mut file, &c[4..12]),
                lower_tex: get_tex(&mut file, &c[12..20]),
                mid_tex: get_tex(&mut file, &c[20..28]),
                sector: sec,
            });
        }
        drop(b_sides);

        let mut linedefs = PsramVec::with_capacity(b_lines.len() / 14);
        for c in b_lines.chunks_exact(14) {
            let rs = read_u16(c, 10);
            let ls = read_u16(c, 12);
            linedefs.push(Linedef {
                v1: (read_u16(c, 0) as usize).min(vertexes.len().saturating_sub(1)),
                v2: (read_u16(c, 2) as usize).min(vertexes.len().saturating_sub(1)),
                flags: read_u16(c, 4),
                special: read_u16(c, 6),
                tag: read_u16(c, 8),
                right_side: if rs == 0xFFFF || (rs as usize) >= sidedefs.len() {
                    None
                } else {
                    Some(rs as usize)
                },
                left_side: if ls == 0xFFFF || (ls as usize) >= sidedefs.len() {
                    None
                } else {
                    Some(ls as usize)
                },
            });
        }
        drop(b_lines);

        let mut segs = PsramVec::with_capacity(b_segs.len() / 12);
        for c in b_segs.chunks_exact(12) {
            segs.push(Seg {
                v1: (read_u16(c, 0) as usize).min(vertexes.len().saturating_sub(1)),
                v2: (read_u16(c, 2) as usize).min(vertexes.len().saturating_sub(1)),
                linedef: (read_u16(c, 6) as usize).min(linedefs.len().saturating_sub(1)),
                direction: read_u16(c, 8),
                offset: read_i16(c, 10) as f32,
            });
        }
        drop(b_segs);

        let mut subsectors = PsramVec::with_capacity(b_ssecs.len() / 4);
        for c in b_ssecs.chunks_exact(4) {
            subsectors.push(Subsector {
                num_segs: read_u16(c, 0) as usize,
                first_seg: read_u16(c, 2) as usize,
            });
        }
        drop(b_ssecs);

        let mut nodes = PsramVec::with_capacity(b_nodes.len() / 28);
        for c in b_nodes.chunks_exact(28) {
            nodes.push(BspNode {
                x: read_i16(c, 0) as f32,
                y: read_i16(c, 2) as f32,
                dx: read_i16(c, 4) as f32,
                dy: read_i16(c, 6) as f32,
                bbox_right: [
                    read_i16(c, 8) as f32,
                    read_i16(c, 10) as f32,
                    read_i16(c, 12) as f32,
                    read_i16(c, 14) as f32,
                ],
                bbox_left: [
                    read_i16(c, 16) as f32,
                    read_i16(c, 18) as f32,
                    read_i16(c, 20) as f32,
                    read_i16(c, 22) as f32,
                ],
                right_child: read_u16(c, 24),
                left_child: read_u16(c, 26),
            });
        }

        Ok(MapData {
            name: target_name,
            things,
            vertexes,
            linedefs,
            sidedefs,
            segs,
            subsectors,
            nodes,
            sectors,
            textures,
            flats,
            sky_tex,
        })
    }

    fn build_demo_map() -> MapData {
        let tex_wall = Self::checker_texture(64, 64, 56, 36);
        let tex_door = Self::checker_texture(64, 64, 184, 164);
        let mut sky_cols = PsramBuf::zeroed(128 * 64, 0);
        for x in 0..128 {
            for y in 0..64 {
                let grad = 64 + ((63 - y) * 31 / 64) as u8;
                sky_cols[x * 64 + y] = grad;
            }
        }
        let tex_sky = WallTexture {
            width: 128,
            height: 64,
            world_width: 256.0,
            world_height: 128.0,
            columns: sky_cols,
            opaque: PsramBuf::zeroed(0, 0),
            has_transparency: false,
        };

        let mut flat_floor = PsramBuf::zeroed(4096, 0);
        let mut flat_ceil = PsramBuf::zeroed(4096, 0);
        let mut flat_grass = PsramBuf::zeroed(4096, 0);
        for y in 0..64 {
            for x in 0..64 {
                let border = x % 32 == 0 || y % 32 == 0;
                flat_floor[y * 64 + x] = if border { 10 } else { 20 };
                flat_ceil[y * 64 + x] = if (x ^ y) & 8 != 0 { 16 } else { 12 };
                flat_grass[y * 64 + x] = 136 + (((x * 7 + y * 13) & 7) as u8);
            }
        }

        let vertexes = vec![
            Vertex { x: -192.0, y: -192.0 },
            Vertex { x: 192.0, y: -192.0 },
            Vertex { x: 192.0, y: 192.0 },
            Vertex { x: 64.0, y: 192.0 },
            Vertex { x: -64.0, y: 192.0 },
            Vertex { x: -192.0, y: 192.0 },
            Vertex { x: 64.0, y: 224.0 },
            Vertex { x: -64.0, y: 224.0 },
            Vertex { x: 256.0, y: 224.0 },
            Vertex { x: 256.0, y: 640.0 },
            Vertex { x: -256.0, y: 640.0 },
            Vertex { x: -256.0, y: 224.0 },
        ];

        let sectors = vec![
            SectorDef {
                floor_h: 0.0,
                ceil_h: 128.0,
                floor_flat: Some(0),
                ceil_flat: Some(1),
                ceil_is_sky: false,
                light: 216,
                special: 0,
                tag: 0,
            },
            SectorDef {
                floor_h: 0.0,
                ceil_h: 0.0,
                floor_flat: Some(0),
                ceil_flat: Some(1),
                ceil_is_sky: false,
                light: 192,
                special: 0,
                tag: 0,
            },
            SectorDef {
                floor_h: 16.0,
                ceil_h: 256.0,
                floor_flat: Some(2),
                ceil_flat: None,
                ceil_is_sky: true,
                light: 248,
                special: 0,
                tag: 0,
            },
        ];

        let sidedefs = vec![
            Sidedef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_tex: None,
                lower_tex: None,
                mid_tex: Some(0),
                sector: 0,
            },
            Sidedef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_tex: Some(1),
                lower_tex: Some(1),
                mid_tex: None,
                sector: 0,
            },
            Sidedef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_tex: Some(1),
                lower_tex: Some(1),
                mid_tex: None,
                sector: 1,
            },
            Sidedef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_tex: Some(1),
                lower_tex: Some(0),
                mid_tex: None,
                sector: 2,
            },
            Sidedef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_tex: None,
                lower_tex: None,
                mid_tex: Some(0),
                sector: 2,
            },
        ];

        let linedefs = vec![
            Linedef { v1: 1, v2: 0, flags: 1, special: 0, tag: 0, right_side: Some(0), left_side: None },
            Linedef { v1: 2, v2: 1, flags: 1, special: 0, tag: 0, right_side: Some(0), left_side: None },
            Linedef { v1: 3, v2: 2, flags: 1, special: 0, tag: 0, right_side: Some(0), left_side: None },
            Linedef { v1: 4, v2: 3, flags: 4, special: 1, tag: 0, right_side: Some(1), left_side: Some(2) },
            Linedef { v1: 5, v2: 4, flags: 1, special: 0, tag: 0, right_side: Some(0), left_side: None },
            Linedef { v1: 0, v2: 5, flags: 1, special: 0, tag: 0, right_side: Some(0), left_side: None },
            Linedef { v1: 6, v2: 3, flags: 1, special: 0, tag: 0, right_side: Some(2), left_side: None },
            Linedef { v1: 7, v2: 6, flags: 4, special: 1, tag: 0, right_side: Some(2), left_side: Some(3) },
            Linedef { v1: 4, v2: 7, flags: 1, special: 0, tag: 0, right_side: Some(2), left_side: None },
            Linedef { v1: 8, v2: 6, flags: 1, special: 0, tag: 0, right_side: Some(4), left_side: None },
            Linedef { v1: 9, v2: 8, flags: 1, special: 0, tag: 0, right_side: Some(4), left_side: None },
            Linedef { v1: 10, v2: 9, flags: 1, special: 0, tag: 0, right_side: Some(4), left_side: None },
            Linedef { v1: 11, v2: 10, flags: 1, special: 0, tag: 0, right_side: Some(4), left_side: None },
            Linedef { v1: 7, v2: 11, flags: 1, special: 0, tag: 0, right_side: Some(4), left_side: None },
        ];

        let segs = vec![
            Seg { v1: 1, v2: 0, linedef: 0, direction: 0, offset: 0.0 },
            Seg { v1: 2, v2: 1, linedef: 1, direction: 0, offset: 0.0 },
            Seg { v1: 3, v2: 2, linedef: 2, direction: 0, offset: 0.0 },
            Seg { v1: 4, v2: 3, linedef: 3, direction: 0, offset: 0.0 },
            Seg { v1: 5, v2: 4, linedef: 4, direction: 0, offset: 0.0 },
            Seg { v1: 0, v2: 5, linedef: 5, direction: 0, offset: 0.0 },
            Seg { v1: 3, v2: 4, linedef: 3, direction: 1, offset: 0.0 },
            Seg { v1: 6, v2: 3, linedef: 6, direction: 0, offset: 0.0 },
            Seg { v1: 7, v2: 6, linedef: 7, direction: 0, offset: 0.0 },
            Seg { v1: 4, v2: 7, linedef: 8, direction: 0, offset: 0.0 },
            Seg { v1: 6, v2: 7, linedef: 7, direction: 1, offset: 0.0 },
            Seg { v1: 8, v2: 6, linedef: 9, direction: 0, offset: 0.0 },
            Seg { v1: 9, v2: 8, linedef: 10, direction: 0, offset: 0.0 },
            Seg { v1: 10, v2: 9, linedef: 11, direction: 0, offset: 0.0 },
            Seg { v1: 11, v2: 10, linedef: 12, direction: 0, offset: 0.0 },
            Seg { v1: 7, v2: 11, linedef: 13, direction: 0, offset: 0.0 },
        ];

        let subsectors = vec![
            Subsector { num_segs: 6, first_seg: 0 },
            Subsector { num_segs: 4, first_seg: 6 },
            Subsector { num_segs: 6, first_seg: 10 },
        ];

        let nodes = vec![
            BspNode {
                x: 0.0,
                y: 224.0,
                dx: 64.0,
                dy: 0.0,
                bbox_right: [224.0, 192.0, -64.0, 64.0],
                bbox_left: [640.0, 224.0, -256.0, 256.0],
                right_child: 0x8000 | 1,
                left_child: 0x8000 | 2,
            },
            BspNode {
                x: 0.0,
                y: 192.0,
                dx: 64.0,
                dy: 0.0,
                bbox_right: [192.0, -192.0, -192.0, 192.0],
                bbox_left: [640.0, 192.0, -256.0, 256.0],
                right_child: 0x8000 | 0,
                left_child: 0,
            },
        ];

        let things = vec![
            ThingDef { x: 0.0, y: -112.0, angle_deg: 90.0, thing_type: 1, flags: 7 },
            ThingDef { x: -80.0, y: 40.0, angle_deg: 0.0, thing_type: 2001, flags: 7 },   // Shotgun
            ThingDef { x: 80.0, y: 40.0, angle_deg: 0.0, thing_type: 2018, flags: 7 },    // Green Armor
            ThingDef { x: 0.0, y: 340.0, angle_deg: 270.0, thing_type: 2035, flags: 7 },  // Barrel
            ThingDef { x: -72.0, y: 380.0, angle_deg: 270.0, thing_type: 3004, flags: 7 }, // Zombieman
            ThingDef { x: 96.0, y: 470.0, angle_deg: 270.0, thing_type: 3001, flags: 7 },  // Imp
            ThingDef { x: -120.0, y: 520.0, angle_deg: 0.0, thing_type: 2012, flags: 7 }, // Medikit
        ];

        MapData {
            name: String::from("DEMO"),
            things: PsramVec::from_slice(&things),
            vertexes: PsramVec::from_slice(&vertexes),
            linedefs: PsramVec::from_slice(&linedefs),
            sidedefs: PsramVec::from_slice(&sidedefs),
            segs: PsramVec::from_slice(&segs),
            subsectors: PsramVec::from_slice(&subsectors),
            nodes: PsramVec::from_slice(&nodes),
            sectors: PsramVec::from_slice(&sectors),
            textures: vec![tex_wall, tex_door, tex_sky],
            flats: vec![flat_floor, flat_ceil, flat_grass],
            sky_tex: 2,
        }
    }
}
