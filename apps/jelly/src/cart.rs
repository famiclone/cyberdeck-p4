use alloc::{
    boxed::Box,
    string::String,
    vec,
    vec::Vec,
};

pub const GFX_W: usize = 128;
pub const GFX_H: usize = 128;
pub const NUM_SPRITES: usize = 256;
pub const MAP_W: usize = 128;
pub const MAP_H: usize = 64;
pub const NUM_SFX: usize = 64;
pub const NOTES_PER_SFX: usize = 32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SfxNote {
    pub pitch: u8,  // 0..63
    pub wave: u8,   // 0..7
    pub vol: u8,    // 0..7
    pub effect: u8, // 0..7
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SfxPattern {
    pub editor_mode: u8,
    pub speed: u8,
    pub loop_start: u8,
    pub loop_end: u8,
    pub notes: [SfxNote; NOTES_PER_SFX],
}

impl Default for SfxPattern {
    fn default() -> Self {
        Self {
            editor_mode: 0,
            speed: 16,
            loop_start: 0,
            loop_end: 0,
            notes: [SfxNote::default(); NOTES_PER_SFX],
        }
    }
}

impl SfxPattern {
    pub fn is_empty(&self) -> bool {
        self.loop_start == 0
            && self.loop_end == 0
            && (self.speed == 16 || self.speed == 0)
            && self.notes.iter().all(|n| n.vol == 0)
    }
}

#[derive(Clone)]
pub struct Cartridge {
    pub code: String,
    pub gfx: Box<[u8]>,
    pub gff: Box<[u8]>,
    pub map: Box<[u8]>,
    pub sfx: Box<[SfxPattern]>,
}

impl Default for Cartridge {
    #[inline(never)]
    fn default() -> Self {
        let mut sfx_vec = Vec::with_capacity(NUM_SFX);
        sfx_vec.resize_with(NUM_SFX, SfxPattern::default);
        Self {
            code: String::new(),
            gfx: vec![0u8; GFX_W * GFX_H].into_boxed_slice(),
            gff: vec![0u8; NUM_SPRITES].into_boxed_slice(),
            map: vec![0u8; MAP_W * MAP_H].into_boxed_slice(),
            sfx: sfx_vec.into_boxed_slice(),
        }
    }
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[inline]
fn hex_byte(hi: u8, lo: u8) -> u8 {
    let h = hex_val(hi).unwrap_or(0);
    let l = hex_val(lo).unwrap_or(0);
    (h << 4) | l
}

#[inline]
const fn to_hex(n: u8) -> char {
    let v = n & 0x0F;
    if v < 10 {
        (b'0' + v) as char
    } else {
        (b'a' + (v - 10)) as char
    }
}

#[inline]
fn push_hex_byte(out: &mut String, b: u8) {
    out.push(to_hex(b >> 4));
    out.push(to_hex(b & 0x0F));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Header,
    Lua,
    Gfx,
    Gfx8,
    Gff,
    Map,
    Sfx,
    Other,
}

impl Cartridge {
    #[inline(never)]
    pub fn from_demo() -> Self {
        Self::parse(DEFAULT_TEST_JELLY)
    }

    #[inline(never)]
    pub fn parse(raw: &str) -> Self {
        let mut cart = Self::default();
        let has_header = raw.lines().take(4).any(|l| {
            let t = l.trim();
            t.starts_with("jelly-8 cartridge")
                || t.starts_with("jelly cartridge")
                || t.starts_with("pico-8 cartridge")
        });
        let has_lua_tag = raw.lines().any(|l| l.trim() == "__lua__");

        let mut sec = if !has_header && !has_lua_tag {
            Section::Lua
        } else {
            Section::Header
        };

        let mut lua_lines: Vec<&str> = Vec::new();
        let mut gfx_row = 0usize;
        let mut gff_row = 0usize;
        let mut map_row = 0usize;
        let mut sfx_row = 0usize;

        for raw_line in raw.lines() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let trimmed = line.trim();
            match trimmed {
                "__lua__" => {
                    sec = Section::Lua;
                    continue;
                }
                "__gfx__" => {
                    sec = Section::Gfx;
                    gfx_row = 0;
                    continue;
                }
                "__gfx8__" => {
                    sec = Section::Gfx8;
                    gfx_row = 0;
                    continue;
                }
                "__gff__" => {
                    sec = Section::Gff;
                    gff_row = 0;
                    continue;
                }
                "__map__" => {
                    sec = Section::Map;
                    map_row = 0;
                    continue;
                }
                "__sfx__" => {
                    sec = Section::Sfx;
                    sfx_row = 0;
                    continue;
                }
                "__label__" | "__music__" => {
                    sec = Section::Other;
                    continue;
                }
                _ => {}
            }

            match sec {
                Section::Header | Section::Other => {}
                Section::Lua => {
                    lua_lines.push(line);
                }
                Section::Gfx => {
                    if trimmed.is_empty() {
                        continue;
                    }
                    if gfx_row < GFX_H {
                        let bytes = trimmed.as_bytes();
                        let limit = bytes.len().min(GFX_W);
                        let row_off = gfx_row * GFX_W;
                        for x in 0..limit {
                            if let Some(v) = hex_val(bytes[x]) {
                                cart.gfx[row_off + x] = v;
                            }
                        }
                        gfx_row += 1;
                    }
                }
                Section::Gfx8 => {
                    if trimmed.is_empty() {
                        continue;
                    }
                    if gfx_row < GFX_H {
                        let bytes = trimmed.as_bytes();
                        let pairs = (bytes.len() / 2).min(GFX_W);
                        let row_off = gfx_row * GFX_W;
                        for x in 0..pairs {
                            cart.gfx[row_off + x] = hex_byte(bytes[x * 2], bytes[x * 2 + 1]);
                        }
                        gfx_row += 1;
                    }
                }
                Section::Gff => {
                    if trimmed.is_empty() {
                        continue;
                    }
                    if gff_row < 2 {
                        let bytes = trimmed.as_bytes();
                        let pairs = (bytes.len() / 2).min(128);
                        let base = gff_row * 128;
                        for i in 0..pairs {
                            cart.gff[base + i] = hex_byte(bytes[i * 2], bytes[i * 2 + 1]);
                        }
                        gff_row += 1;
                    }
                }
                Section::Map => {
                    if trimmed.is_empty() {
                        continue;
                    }
                    if map_row < MAP_H {
                        let bytes = trimmed.as_bytes();
                        let pairs = (bytes.len() / 2).min(MAP_W);
                        let base = map_row * MAP_W;
                        for x in 0..pairs {
                            cart.map[base + x] = hex_byte(bytes[x * 2], bytes[x * 2 + 1]);
                        }
                        map_row += 1;
                    }
                }
                Section::Sfx => {
                    if trimmed.is_empty() {
                        continue;
                    }
                    if sfx_row < NUM_SFX {
                        let b = trimmed.as_bytes();
                        if b.len() >= 8 {
                            let pat = &mut cart.sfx[sfx_row];
                            pat.editor_mode = hex_byte(b[0], b[1]);
                            pat.speed = hex_byte(b[2], b[3]).max(1);
                            pat.loop_start = hex_byte(b[4], b[5]);
                            pat.loop_end = hex_byte(b[6], b[7]);
                            pat.notes.fill(SfxNote::default());
                            let mut off = 8usize;
                            for step in 0..NOTES_PER_SFX {
                                if off + 5 > b.len() {
                                    break;
                                }
                                let pitch = hex_byte(b[off], b[off + 1]) & 0x3F;
                                let wave = hex_val(b[off + 2]).unwrap_or(0) & 0x07;
                                let vol = hex_val(b[off + 3]).unwrap_or(0) & 0x07;
                                let effect = hex_val(b[off + 4]).unwrap_or(0) & 0x07;
                                pat.notes[step] = SfxNote {
                                    pitch,
                                    wave,
                                    vol,
                                    effect,
                                };
                                off += 5;
                            }
                        }
                        sfx_row += 1;
                    }
                }
            }
        }

        while lua_lines.last().map(|l| l.is_empty()).unwrap_or(false) {
            lua_lines.pop();
        }
        cart.code = lua_lines.join("\n");
        cart
    }

    #[allow(dead_code)]
    #[inline(never)]
    pub fn serialize(&self) -> String {
        let mut out = String::with_capacity(self.code.len() + 8192);
        out.push_str("jelly-8 cartridge // p4-cyberdeck\nversion 1\n__lua__\n");
        out.push_str(&self.code);
        if !self.code.ends_with('\n') {
            out.push('\n');
        }

        // __gfx8__ (256-color) or __gfx__ (16-color)
        let mut last_gfx_row = 0usize;
        let mut uses_8bit = false;
        for y in 0..GFX_H {
            let row = &self.gfx[y * GFX_W..(y + 1) * GFX_W];
            for &p in row {
                if p != 0 {
                    last_gfx_row = y + 1;
                }
                if p > 15 {
                    uses_8bit = true;
                }
            }
        }
        if last_gfx_row > 0 {
            if uses_8bit {
                out.push_str("__gfx8__\n");
                for y in 0..last_gfx_row.max(8).min(GFX_H) {
                    let row = &self.gfx[y * GFX_W..(y + 1) * GFX_W];
                    for &p in row {
                        push_hex_byte(&mut out, p);
                    }
                    out.push('\n');
                }
            } else {
                out.push_str("__gfx__\n");
                for y in 0..last_gfx_row.max(8).min(GFX_H) {
                    let row = &self.gfx[y * GFX_W..(y + 1) * GFX_W];
                    for &p in row {
                        out.push(to_hex(p));
                    }
                    out.push('\n');
                }
            }
        }

        // __gff__
        if self.gff.iter().any(|&f| f != 0) {
            out.push_str("__gff__\n");
            for r in 0..2 {
                for i in 0..128 {
                    push_hex_byte(&mut out, self.gff[r * 128 + i]);
                }
                out.push('\n');
            }
        }

        // __map__: emit up to last non-zero row
        let mut last_map_row = 0usize;
        for y in 0..MAP_H {
            let row = &self.map[y * MAP_W..(y + 1) * MAP_W];
            if row.iter().any(|&t| t != 0) {
                last_map_row = y + 1;
            }
        }
        if last_map_row > 0 {
            out.push_str("__map__\n");
            for y in 0..last_map_row {
                let row = &self.map[y * MAP_W..(y + 1) * MAP_W];
                for &t in row {
                    push_hex_byte(&mut out, t);
                }
                out.push('\n');
            }
        }

        // __sfx__: emit up to last non-empty pattern
        let mut last_sfx = 0usize;
        for (i, pat) in self.sfx.iter().enumerate() {
            if !pat.is_empty() {
                last_sfx = i + 1;
            }
        }
        if last_sfx > 0 {
            out.push_str("__sfx__\n");
            for i in 0..last_sfx {
                let pat = &self.sfx[i];
                push_hex_byte(&mut out, pat.editor_mode);
                push_hex_byte(&mut out, pat.speed.max(1));
                push_hex_byte(&mut out, pat.loop_start);
                push_hex_byte(&mut out, pat.loop_end);
                for n in &pat.notes {
                    push_hex_byte(&mut out, n.pitch & 0x3F);
                    out.push(to_hex(n.wave & 0x07));
                    out.push(to_hex(n.vol & 0x07));
                    out.push(to_hex(n.effect & 0x07));
                }
                out.push('\n');
            }
        }

        out
    }
}

pub const DEFAULT_TEST_JELLY: &str = r#"jelly-8 cartridge // p4-cyberdeck
version 1
__lua__
-- cyber-jelly 60fps showcase
-- arrows/wasd: move & jump
-- z/space/x or touch: plasma!
-- esc: pause / open jelly ide

function _init()
  px=76 py=64 vx=0 vy=0
  dir=1 grounded=false
  cd=0 score=0 best=0
  hp=3 inv=0 shake=0
  t_ticks=0
  bullets={}
  drones={}
  orbs={}
  parts={}
  stars={}
  for i=1,28 do
    add(stars,{
      x=rnd(160),
      y=rnd(88),
      s=0.25+rnd(0.9),
      c=(i%3==0) and 12 or ((i%2==0) and 13 or 1)
    })
  end
  spawn_orb()
  spawn_orb()
  spawn_drone()
end

function solid_at(x,y)
  local tx=flr(x/8)
  local ty=flr(y/8)
  if tx<0 or tx>=20 then return true end
  if ty<0 then return false end
  if ty>=12 then return true end
  return fget(mget(tx,ty),0)
end

function spawn_orb()
  add(orbs,{
    x=16+rnd(128),
    y=18+rnd(54),
    t=rnd(1)
  })
end

function spawn_drone()
  local side=rnd(1)<0.5 and 12 or 140
  add(drones,{
    x=side,
    y=16+rnd(46),
    vx=(side<80) and (0.55+rnd(0.4)) or -(0.55+rnd(0.4)),
    vy=0.35,
    hp=2
  })
end

function burst(x,y,col,n)
  for i=1,n do
    local a=rnd(1)
    local sp=0.5+rnd(1.8)
    add(parts,{
      x=x,y=y,
      vx=cos(a)*sp,
      vy=sin(a)*sp,
      c=col,
      life=14+flr(rnd(12))
    })
  end
end

function shoot(tx)
  if cd>0 then return end
  cd=8
  local d=dir
  if tx then
    d=(tx>=px+4) and 1 or -1
    dir=d
  end
  add(bullets,{
    x=px+4+d*5,
    y=py+3,
    vx=d*3.4
  })
  sfx(1)
end

function _update60()
  t_ticks+=1
  if shake>0 then shake-=1 end
  if cd>0 then cd-=1 end
  if inv>0 then inv-=1 end

  -- restarts when hp==0
  if hp<=0 then
    if btnp(4) or btnp(5) then
      if score>best then best=score end
      local keep=best
      _init()
      best=keep
    end
    return
  end

  -- starfield
  for s in all(stars) do
    s.x-=s.s
    if s.x<0 then s.x=160 s.y=rnd(88) end
  end

  -- controls (keyboard + touch)
  local tp,tx,ty,tjp=touch()
  local ax=0
  if btn(0) then ax=-1 dir=-1 end
  if btn(1) then ax=1 dir=1 end
  if tp then
    if tx<px-6 then ax=-1 dir=-1
    elseif tx>px+14 then ax=1 dir=1 end
    if tjp and ty<py then
      if grounded then vy=-3.15 grounded=false sfx(0) end
    end
    shoot(tx)
  end

  vx=vx*0.74+ax*0.52
  if (btnp(2) or btnp(4)) and grounded then
    vy=-3.25
    grounded=false
    burst(px+4,py+8,12,6)
    sfx(0)
  end
  if btn(5) then shoot(nil) end

  vy=min(vy+0.16,3.4)

  -- horizontal move
  local nx=px+vx
  if vx>0 then
    if solid_at(nx+7,py+1) or solid_at(nx+7,py+7) then
      nx=flr((nx+7)/8)*8-8 vx=0
    end
  elseif vx<0 then
    if solid_at(nx,py+1) or solid_at(nx,py+7) then
      nx=flr(nx/8)*8+8 vx=0
    end
  end
  px=nx

  -- vertical move
  local ny=py+vy
  grounded=false
  if vy>0 then
    if solid_at(px+1,ny+8) or solid_at(px+6,ny+8) then
      ny=flr((ny+8)/8)*8-8
      vy=0
      grounded=true
    end
  elseif vy<0 then
    if solid_at(px+1,ny) or solid_at(px+6,ny) then
      ny=flr(ny/8)*8+8
      vy=0
    end
  end
  py=ny

  -- bullets
  for b in all(bullets) do
    b.x+=b.vx
    if b.x<0 or b.x>160 or solid_at(b.x,b.y) then
      burst(b.x,b.y,12,4)
      del(bullets,b)
    end
  end

  -- orbs
  for o in all(orbs) do
    o.t+=0.02
    if abs((px+4)-(o.x+4))<7 and abs((py+4)-(o.y+4))<7 then
      score+=10
      if score>best then best=score end
      burst(o.x+4,o.y+4,10,12)
      sfx(2)
      del(orbs,o)
      spawn_orb()
      if #drones<5 and score%20==0 then
        spawn_drone()
      end
    end
  end

  -- drones
  if t_ticks%210==0 and #drones<4 then
    spawn_drone()
  end
  for d in all(drones) do
    d.x+=d.vx
    d.y+=sin(t_ticks*0.015+d.x*0.01)*0.45
    if d.x<8 or d.x>144 then d.vx=-d.vx end
    d.y=mid(12,d.y,78)

    -- bullet hit
    for b in all(bullets) do
      if abs(b.x-(d.x+4))<6 and abs(b.y-(d.y+4))<6 then
        d.hp-=1
        del(bullets,b)
        burst(d.x+4,d.y+4,9,6)
        if d.hp<=0 then
          score+=25
          if score>best then best=score end
          shake=6
          burst(d.x+4,d.y+4,8,16)
          sfx(3)
          del(drones,d)
          break
        end
      end
    end

    -- player hit
    if inv==0 and abs((px+4)-(d.x+4))<6 and abs((py+4)-(d.y+4))<6 then
      hp-=1
      inv=60
      shake=8
      vy=-2.2
      burst(px+4,py+4,14,14)
      sfx(3)
    end
  end

  -- particles
  for p in all(parts) do
    p.x+=p.vx
    p.y+=p.vy
    p.vy+=0.05
    p.life-=1
    if p.life<=0 then del(parts,p) end
  end
end

function _draw()
  cls(0)
  if shake>0 then
    camera(rnd(4)-2,rnd(4)-2)
  else
    camera(0,0)
  end

  -- subtle cyber horizon glow
  rectfill(0,74,159,95,1)
  line(0,74,159,74,13)

  for s in all(stars) do
    pset(s.x,s.y,s.c)
  end

  -- level tilemap
  map(0,0,0,0,20,13)

  -- orbs
  for o in all(orbs) do
    local oy=o.y+sin(o.t)*2
    spr(3,o.x,oy)
  end

  -- drones
  local df=4+flr((t_ticks/8)%2)
  for d in all(drones) do
    spr(df,d.x,d.y,1,1,d.vx<0,false)
  end

  -- bullets
  for b in all(bullets) do
    spr(6,b.x-4,b.y-4)
  end

  -- player
  if inv%4<2 and hp>0 then
    local pf=1+flr((t_ticks/10)%2)
    spr(pf,px,py,1,1,dir<0,false)
  end

  -- particles
  for p in all(parts) do
    pset(p.x,p.y,p.c)
  end

  -- hud
  camera(0,0)
  rectfill(0,0,159,8,1)
  print("SCORE:"..score,3,2,11)
  print("HP:"..hp,68,2,hp>1 and 14 or 8)
  print(stat(7).."FPS",132,2,12)

  if hp<=0 then
    rectfill(26,34,134,66,0)
    rect(26,34,134,66,8)
    print("SYSTEM OVERLOAD!",48,41,8)
    print("SCORE:"..score.."  BEST:"..best,40,49,7)
    print("PRESS Z/X TO REBOOT",42,57,10)
  end
end
__gfx__
00000000002222000000000000099000006006006000000600000000ccccccccdddddddd00000000000000000000000000000000000000000000000000000000
0000000002eeee2002222220009aa9000288882002888820001cc1001b1111b1d111111500000000000000000000000000000000000000000000000000000000
000000002e7eee722e7eee7209a77a90288aa882288aa88201c77c10111dd111d155551500000000000000000000000000000000000000000000000000000000
000000002e0eee022e0eee029a7aaa9928a78a822887a8821c7777c111111111d151151500000000000000000000000000000000000000000000000000000000
000000002eeeeee22eeeeee29aaaaa99288888822888888201c77c101d1111d1d151151500000000000000000000000000000000000000000000000000000000
0000000002cccc2002cccc2009aaaa900282282002288220001cc10011111111d155551500000000000000000000000000000000000000000000000000000000
000000000c0cc0c000c00c000099990006000060006006000000000011d11d11d111111500000000000000000000000000000000000000000000000000000000
00000000c000000c0c0000c000099000600000060600006000000000000000005555555500000000000000000000000000000000000000000000000000000000
__gff__
00000000000000010100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000
00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000
__map__
0000000000000000000000000000000000000000
0800000000000000000000000000000000000008
0800000000000000000000000000000000000008
0800000000000000000000000000000000000008
0800000000000000000000000000000000000008
0800000707070000000000000000070707000008
0800000000000000000000000000000000000008
0800000000000000000000000000000000000008
0800000000000000070707070000000000000008
0800000000000000000000000000000000000008
0800000000000000000000000000000000000008
0800000000000000000000000000000000000008
0807070707070707070707070707070707070708
__sfx__
00040000180501c0502005023050270502c0403003033020000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000
000300002826324253202531c24318233142230000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000
00050000245602b560305603755537535375150000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000
000600001867314663106530c65309645066350462502615000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000
"#;
