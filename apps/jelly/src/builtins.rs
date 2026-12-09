use crate::{
    cart::{GFX_H, GFX_W, MAP_H, MAP_W, NOTES_PER_SFX, NUM_SPRITES},
    gfx::ResMode,
    lua::{format_num, Env, LuaTable, Value, Vm},
};
use alloc::{
    format,
    rc::Rc,
    string::{String, ToString},
    vec::Vec,
};
use core::{cell::RefCell, f32::consts::PI};
use cyberdeck_sdk::{
    abi::{MEM_CAP_INTERNAL, MEM_CAP_PSRAM},
    log_str, mem, time_us,
};
use libm::{acosf, asinf, atan2f, ceilf, cosf, floorf, powf, sinf, sqrtf, tanf};

pub struct SmallRets {
    pub vals: [Value; 6],
    pub len: usize,
}

impl SmallRets {
    #[inline]
    pub fn empty() -> Self {
        Self {
            vals: [
                Value::Nil,
                Value::Nil,
                Value::Nil,
                Value::Nil,
                Value::Nil,
                Value::Nil,
            ],
            len: 0,
        }
    }

    #[inline]
    pub fn one(v: Value) -> Self {
        let mut s = Self::empty();
        s.vals[0] = v;
        s.len = 1;
        s
    }

    #[inline]
    pub fn two(a: Value, b: Value) -> Self {
        let mut s = Self::empty();
        s.vals[0] = a;
        s.vals[1] = b;
        s.len = 2;
        s
    }

    #[inline]
    pub fn three(a: Value, b: Value, c: Value) -> Self {
        let mut s = Self::empty();
        s.vals[0] = a;
        s.vals[1] = b;
        s.vals[2] = c;
        s.len = 3;
        s
    }

    #[inline]
    pub fn four(a: Value, b: Value, c: Value, d: Value) -> Self {
        let mut s = Self::empty();
        s.vals[0] = a;
        s.vals[1] = b;
        s.vals[2] = c;
        s.vals[3] = d;
        s.len = 4;
        s
    }

    #[inline]
    pub fn push(&mut self, v: Value) {
        if self.len < 6 {
            self.vals[self.len] = v;
            self.len += 1;
        }
    }
}

// Native function IDs
const FN_CLS: u16 = 1;
const FN_COLOR: u16 = 2;
const FN_CAMERA: u16 = 3;
const FN_CLIP: u16 = 4;
const FN_PAL: u16 = 5;
const FN_PALT: u16 = 6;
const FN_RGB: u16 = 7;
const FN_RES: u16 = 8;
const FN_SW: u16 = 9;
const FN_SH: u16 = 10;
const FN_PSET: u16 = 11;
const FN_PGET: u16 = 12;
const FN_LINE: u16 = 13;
const FN_RECT: u16 = 14;
const FN_RECTFILL: u16 = 15;
const FN_CIRC: u16 = 16;
const FN_CIRCFILL: u16 = 17;
const FN_OVAL: u16 = 18;
const FN_OVALFILL: u16 = 19;
const FN_TRI: u16 = 20;
const FN_TRIFILL: u16 = 21;
const FN_SPR: u16 = 22;
const FN_SSPR: u16 = 23;
const FN_SGET: u16 = 24;
const FN_SSET: u16 = 25;
const FN_FGET: u16 = 26;
const FN_FSET: u16 = 27;
const FN_MGET: u16 = 28;
const FN_MSET: u16 = 29;
const FN_MAP: u16 = 30;
const FN_PRINT: u16 = 31;
const FN_CURSOR: u16 = 32;

const FN_SFX: u16 = 40;
const FN_TONE: u16 = 41;

const FN_BTN: u16 = 45;
const FN_BTNP: u16 = 46;
const FN_KEY: u16 = 47;
const FN_KEYP: u16 = 48;
const FN_TOUCH: u16 = 49;

const FN_FLR: u16 = 50;
const FN_CEIL: u16 = 51;
const FN_ABS: u16 = 52;
const FN_SGN: u16 = 53;
const FN_MIN: u16 = 54;
const FN_MAX: u16 = 55;
const FN_MID: u16 = 56;
const FN_SQRT: u16 = 57;
const FN_PICO_SIN: u16 = 58;
const FN_PICO_COS: u16 = 59;
const FN_PICO_ATAN2: u16 = 60;
const FN_RND: u16 = 61;
const FN_SRAND: u16 = 62;
const FN_BAND: u16 = 63;
const FN_BOR: u16 = 64;
const FN_BXOR: u16 = 65;
const FN_BNOT: u16 = 66;
const FN_SHL: u16 = 67;
const FN_SHR: u16 = 68;

const FN_ADD: u16 = 70;
const FN_DEL: u16 = 71;
const FN_DELI: u16 = 72;
const FN_COUNT: u16 = 73;
const FN_ALL: u16 = 74;
const FN_ALL_NEXT: u16 = 75;
const FN_FOREACH: u16 = 76;
const FN_PAIRS: u16 = 77;
const FN_NEXT: u16 = 78;
const FN_IPAIRS: u16 = 79;
const FN_INEXT: u16 = 80;

const FN_SUB: u16 = 85;
const FN_CHR: u16 = 86;
const FN_ORD: u16 = 87;
const FN_SPLIT: u16 = 88;
const FN_TOSTR: u16 = 89;
const FN_TONUM: u16 = 90;
const FN_TYPE: u16 = 91;
const FN_TIME: u16 = 92;
const FN_STAT: u16 = 93;
const FN_PRINTH: u16 = 94;
const FN_ASSERT: u16 = 95;
const FN_ERROR: u16 = 96;
const FN_PCALL: u16 = 97;
const FN_SETMETATABLE: u16 = 98;
const FN_GETMETATABLE: u16 = 99;
const FN_RAWGET: u16 = 100;
const FN_RAWSET: u16 = 101;
const FN_CARTDATA: u16 = 102;
const FN_DGET: u16 = 103;
const FN_DSET: u16 = 104;

// Standard Lua `math.*`, `string.*`, `table.*`
const FN_MATH_SIN: u16 = 110;
const FN_MATH_COS: u16 = 111;
const FN_MATH_TAN: u16 = 112;
const FN_MATH_ASIN: u16 = 113;
const FN_MATH_ACOS: u16 = 114;
const FN_MATH_ATAN2: u16 = 115;
const FN_MATH_RAD: u16 = 116;
const FN_MATH_DEG: u16 = 117;
const FN_MATH_RANDOM: u16 = 118;
const FN_MATH_POW: u16 = 119;

const FN_STR_LEN: u16 = 130;
const FN_STR_UPPER: u16 = 131;
const FN_STR_LOWER: u16 = 132;
const FN_STR_REP: u16 = 133;
const FN_STR_FIND: u16 = 134;
const FN_STR_FORMAT: u16 = 135;

const FN_TBL_INSERT: u16 = 140;
const FN_TBL_REMOVE: u16 = 141;
const FN_TBL_CONCAT: u16 = 142;

fn set_tbl_fn(vm: &mut Vm, tbl: &Rc<RefCell<LuaTable>>, name: &str, id: u16) {
    let sym = vm.intern(name);
    tbl.borrow_mut().set_field(sym, Value::Native(id));
}

#[inline(never)]
pub fn register_all(vm: &mut Vm) {
    // Graphics & Map
    vm.set_global_native("cls", FN_CLS);
    vm.set_global_native("color", FN_COLOR);
    vm.set_global_native("camera", FN_CAMERA);
    vm.set_global_native("clip", FN_CLIP);
    vm.set_global_native("pal", FN_PAL);
    vm.set_global_native("palt", FN_PALT);
    vm.set_global_native("rgb", FN_RGB);
    vm.set_global_native("res", FN_RES);
    vm.set_global_native("sw", FN_SW);
    vm.set_global_native("sh", FN_SH);
    vm.set_global_native("pset", FN_PSET);
    vm.set_global_native("pget", FN_PGET);
    vm.set_global_native("line", FN_LINE);
    vm.set_global_native("rect", FN_RECT);
    vm.set_global_native("rectfill", FN_RECTFILL);
    vm.set_global_native("circ", FN_CIRC);
    vm.set_global_native("circfill", FN_CIRCFILL);
    vm.set_global_native("oval", FN_OVAL);
    vm.set_global_native("ovalfill", FN_OVALFILL);
    vm.set_global_native("tri", FN_TRI);
    vm.set_global_native("trifill", FN_TRIFILL);
    vm.set_global_native("spr", FN_SPR);
    vm.set_global_native("sspr", FN_SSPR);
    vm.set_global_native("sget", FN_SGET);
    vm.set_global_native("sset", FN_SSET);
    vm.set_global_native("fget", FN_FGET);
    vm.set_global_native("fset", FN_FSET);
    vm.set_global_native("mget", FN_MGET);
    vm.set_global_native("mset", FN_MSET);
    vm.set_global_native("map", FN_MAP);
    vm.set_global_native("tline", FN_MAP);
    vm.set_global_native("print", FN_PRINT);
    vm.set_global_native("cursor", FN_CURSOR);

    // Sound
    vm.set_global_native("sfx", FN_SFX);
    vm.set_global_native("tone", FN_TONE);

    // Input
    vm.set_global_native("btn", FN_BTN);
    vm.set_global_native("btnp", FN_BTNP);
    vm.set_global_native("key", FN_KEY);
    vm.set_global_native("keyp", FN_KEYP);
    vm.set_global_native("touch", FN_TOUCH);

    // PICO-8 Math
    vm.set_global_native("flr", FN_FLR);
    vm.set_global_native("ceil", FN_CEIL);
    vm.set_global_native("abs", FN_ABS);
    vm.set_global_native("sgn", FN_SGN);
    vm.set_global_native("min", FN_MIN);
    vm.set_global_native("max", FN_MAX);
    vm.set_global_native("mid", FN_MID);
    vm.set_global_native("sqrt", FN_SQRT);
    vm.set_global_native("sin", FN_PICO_SIN);
    vm.set_global_native("cos", FN_PICO_COS);
    vm.set_global_native("atan2", FN_PICO_ATAN2);
    vm.set_global_native("rnd", FN_RND);
    vm.set_global_native("srand", FN_SRAND);
    vm.set_global_native("band", FN_BAND);
    vm.set_global_native("bor", FN_BOR);
    vm.set_global_native("bxor", FN_BXOR);
    vm.set_global_native("bnot", FN_BNOT);
    vm.set_global_native("shl", FN_SHL);
    vm.set_global_native("shr", FN_SHR);

    // Tables & Iterators
    vm.set_global_native("add", FN_ADD);
    vm.set_global_native("del", FN_DEL);
    vm.set_global_native("deli", FN_DELI);
    vm.set_global_native("count", FN_COUNT);
    vm.set_global_native("all", FN_ALL);
    vm.set_global_native("foreach", FN_FOREACH);
    vm.set_global_native("pairs", FN_PAIRS);
    vm.set_global_native("next", FN_NEXT);
    vm.set_global_native("ipairs", FN_IPAIRS);

    // Strings & System
    vm.set_global_native("sub", FN_SUB);
    vm.set_global_native("chr", FN_CHR);
    vm.set_global_native("ord", FN_ORD);
    vm.set_global_native("split", FN_SPLIT);
    vm.set_global_native("tostr", FN_TOSTR);
    vm.set_global_native("tostring", FN_TOSTR);
    vm.set_global_native("tonum", FN_TONUM);
    vm.set_global_native("tonumber", FN_TONUM);
    vm.set_global_native("type", FN_TYPE);
    vm.set_global_native("time", FN_TIME);
    vm.set_global_native("t", FN_TIME);
    vm.set_global_native("stat", FN_STAT);
    vm.set_global_native("printh", FN_PRINTH);
    vm.set_global_native("assert", FN_ASSERT);
    vm.set_global_native("error", FN_ERROR);
    vm.set_global_native("pcall", FN_PCALL);
    vm.set_global_native("setmetatable", FN_SETMETATABLE);
    vm.set_global_native("getmetatable", FN_GETMETATABLE);
    vm.set_global_native("rawget", FN_RAWGET);
    vm.set_global_native("rawset", FN_RAWSET);
    vm.set_global_native("cartdata", FN_CARTDATA);
    vm.set_global_native("dget", FN_DGET);
    vm.set_global_native("dset", FN_DSET);

    // `math` module (standard radians!)
    let math_tbl = vm.new_table(0);
    let pi_sym = vm.intern("pi");
    math_tbl.borrow_mut().set_field(pi_sym, Value::Num(PI));
    let huge_sym = vm.intern("huge");
    math_tbl
        .borrow_mut()
        .set_field(huge_sym, Value::Num(f32::INFINITY));
    set_tbl_fn(vm, &math_tbl, "floor", FN_FLR);
    set_tbl_fn(vm, &math_tbl, "ceil", FN_CEIL);
    set_tbl_fn(vm, &math_tbl, "abs", FN_ABS);
    set_tbl_fn(vm, &math_tbl, "min", FN_MIN);
    set_tbl_fn(vm, &math_tbl, "max", FN_MAX);
    set_tbl_fn(vm, &math_tbl, "sqrt", FN_SQRT);
    set_tbl_fn(vm, &math_tbl, "sin", FN_MATH_SIN);
    set_tbl_fn(vm, &math_tbl, "cos", FN_MATH_COS);
    set_tbl_fn(vm, &math_tbl, "tan", FN_MATH_TAN);
    set_tbl_fn(vm, &math_tbl, "asin", FN_MATH_ASIN);
    set_tbl_fn(vm, &math_tbl, "acos", FN_MATH_ACOS);
    set_tbl_fn(vm, &math_tbl, "atan2", FN_MATH_ATAN2);
    set_tbl_fn(vm, &math_tbl, "atan", FN_MATH_ATAN2);
    set_tbl_fn(vm, &math_tbl, "rad", FN_MATH_RAD);
    set_tbl_fn(vm, &math_tbl, "deg", FN_MATH_DEG);
    set_tbl_fn(vm, &math_tbl, "random", FN_MATH_RANDOM);
    set_tbl_fn(vm, &math_tbl, "randomseed", FN_SRAND);
    set_tbl_fn(vm, &math_tbl, "pow", FN_MATH_POW);
    vm.set_global("math", Value::Table(math_tbl));

    // `string` module
    let str_tbl = vm.new_table(0);
    set_tbl_fn(vm, &str_tbl, "len", FN_STR_LEN);
    set_tbl_fn(vm, &str_tbl, "sub", FN_SUB);
    set_tbl_fn(vm, &str_tbl, "char", FN_CHR);
    set_tbl_fn(vm, &str_tbl, "byte", FN_ORD);
    set_tbl_fn(vm, &str_tbl, "upper", FN_STR_UPPER);
    set_tbl_fn(vm, &str_tbl, "lower", FN_STR_LOWER);
    set_tbl_fn(vm, &str_tbl, "rep", FN_STR_REP);
    set_tbl_fn(vm, &str_tbl, "find", FN_STR_FIND);
    set_tbl_fn(vm, &str_tbl, "format", FN_STR_FORMAT);
    vm.set_global("string", Value::Table(str_tbl));

    // `table` module
    let tbl_mod = vm.new_table(0);
    set_tbl_fn(vm, &tbl_mod, "insert", FN_TBL_INSERT);
    set_tbl_fn(vm, &tbl_mod, "remove", FN_TBL_REMOVE);
    set_tbl_fn(vm, &tbl_mod, "concat", FN_TBL_CONCAT);
    vm.set_global("table", Value::Table(tbl_mod));
}

#[inline]
fn arg_i32(args: &[Value], idx: usize, def: i32) -> i32 {
    args.get(idx)
        .and_then(|v| v.as_num())
        .map(|n| floorf(n) as i32)
        .unwrap_or(def)
}

#[inline]
fn arg_f32(args: &[Value], idx: usize, def: f32) -> f32 {
    args.get(idx).and_then(|v| v.as_num()).unwrap_or(def)
}

#[inline]
fn arg_opt_col(args: &[Value], idx: usize, gfx_pen: &mut u8) -> u8 {
    if let Some(n) = args.get(idx).and_then(|v| v.as_num()) {
        let c = (floorf(n) as i32 & 0xFF) as u8;
        *gfx_pen = c;
        c
    } else {
        *gfx_pen
    }
}

#[inline(never)]
pub fn call_native(
    vm: &mut Vm,
    env: &mut Env<'_>,
    id: u16,
    args: &[Value],
) -> Result<SmallRets, String> {
    match id {
        // =====================================================================
        // Graphics & Map
        // =====================================================================
        FN_CLS => {
            let c = (arg_i32(args, 0, 0) & 0xFF) as u8;
            env.gfx.cls(c);
            Ok(SmallRets::empty())
        }
        FN_COLOR => {
            let prev = env.gfx.pen_col;
            env.gfx.pen_col = (arg_i32(args, 0, 6) & 0xFF) as u8;
            Ok(SmallRets::one(Value::Num(prev as f32)))
        }
        FN_CAMERA => {
            let ox = env.gfx.cam_x;
            let oy = env.gfx.cam_y;
            env.gfx.cam_x = arg_i32(args, 0, 0);
            env.gfx.cam_y = arg_i32(args, 1, 0);
            Ok(SmallRets::two(Value::Num(ox as f32), Value::Num(oy as f32)))
        }
        FN_CLIP => {
            if args.is_empty() || args[0].is_nil() {
                env.gfx.reset_clip();
            } else {
                let x = arg_i32(args, 0, 0);
                let y = arg_i32(args, 1, 0);
                let w = arg_i32(args, 2, env.gfx.vw);
                let h = arg_i32(args, 3, env.gfx.vh);
                env.gfx.set_clip(x, y, w, h);
            }
            Ok(SmallRets::empty())
        }
        FN_PAL => {
            if args.is_empty() || args[0].is_nil() {
                env.gfx.reset_pal();
            } else if let Value::Table(ref t) = args[0] {
                let p = arg_i32(args, 1, 0) as u8;
                let b = t.borrow();
                for i in 0..16 {
                    if let Some(Value::Num(c1)) = b.get_raw(&Value::Num(i as f32)) {
                        env.gfx.set_pal(i as u8, (c1 as i32 & 0xFF) as u8, p);
                    }
                }
            } else {
                let c0 = (arg_i32(args, 0, 0) & 0xFF) as u8;
                let c1 = (arg_i32(args, 1, c0 as i32) & 0xFF) as u8;
                let p = arg_i32(args, 2, 0) as u8;
                env.gfx.set_pal(c0, c1, p);
            }
            Ok(SmallRets::empty())
        }
        FN_PALT => {
            if args.is_empty() || args[0].is_nil() {
                env.gfx.transp.fill(false);
                env.gfx.transp[0] = true;
            } else if args.len() == 1 {
                let mask = arg_i32(args, 0, 0) as u16;
                env.gfx.set_palt_mask(mask);
            } else {
                let col = (arg_i32(args, 0, 0) & 0xFF) as u8;
                let tr = args[1].is_truthy();
                env.gfx.set_palt(col, tr);
            }
            Ok(SmallRets::empty())
        }
        FN_RGB => {
            let idx = (arg_i32(args, 0, 0) & 0xFF) as u8;
            let r = arg_i32(args, 1, 0).clamp(0, 255) as u8;
            let g = arg_i32(args, 2, 0).clamp(0, 255) as u8;
            let b = arg_i32(args, 3, 0).clamp(0, 255) as u8;
            env.gfx.set_rgb(idx, r, g, b);
            Ok(SmallRets::empty())
        }
        FN_RES => {
            if let Some(m) = args.first().and_then(|v| v.as_num()) {
                env.gfx.set_res_mode(ResMode::from_i32(m as i32));
            }
            Ok(SmallRets::two(
                Value::Num(env.gfx.vw as f32),
                Value::Num(env.gfx.vh as f32),
            ))
        }
        FN_SW => Ok(SmallRets::one(Value::Num(env.gfx.vw as f32))),
        FN_SH => Ok(SmallRets::one(Value::Num(env.gfx.vh as f32))),
        FN_PSET => {
            let x = arg_i32(args, 0, 0);
            let y = arg_i32(args, 1, 0);
            let col = arg_opt_col(args, 2, &mut env.gfx.pen_col);
            env.gfx.pset(x, y, col);
            Ok(SmallRets::empty())
        }
        FN_PGET => {
            let x = arg_i32(args, 0, 0);
            let y = arg_i32(args, 1, 0);
            Ok(SmallRets::one(Value::Num(env.gfx.pget(x, y) as f32)))
        }
        FN_LINE => {
            if args.is_empty() {
                env.gfx.line_last = None;
            } else if args.len() <= 3 {
                let x1 = arg_i32(args, 0, 0);
                let y1 = arg_i32(args, 1, 0);
                let col = arg_opt_col(args, 2, &mut env.gfx.pen_col);
                if let Some((x0, y0)) = env.gfx.line_last {
                    env.gfx.line(x0, y0, x1, y1, col);
                } else {
                    env.gfx.line_last = Some((x1, y1));
                }
            } else {
                let x0 = arg_i32(args, 0, 0);
                let y0 = arg_i32(args, 1, 0);
                let x1 = arg_i32(args, 2, 0);
                let y1 = arg_i32(args, 3, 0);
                let col = arg_opt_col(args, 4, &mut env.gfx.pen_col);
                env.gfx.line(x0, y0, x1, y1, col);
            }
            Ok(SmallRets::empty())
        }
        FN_RECT => {
            let x0 = arg_i32(args, 0, 0);
            let y0 = arg_i32(args, 1, 0);
            let x1 = arg_i32(args, 2, 0);
            let y1 = arg_i32(args, 3, 0);
            let col = arg_opt_col(args, 4, &mut env.gfx.pen_col);
            env.gfx.rect(x0, y0, x1, y1, col);
            Ok(SmallRets::empty())
        }
        FN_RECTFILL => {
            let x0 = arg_i32(args, 0, 0);
            let y0 = arg_i32(args, 1, 0);
            let x1 = arg_i32(args, 2, 0);
            let y1 = arg_i32(args, 3, 0);
            let col = arg_opt_col(args, 4, &mut env.gfx.pen_col);
            env.gfx.rectfill(x0, y0, x1, y1, col);
            Ok(SmallRets::empty())
        }
        FN_CIRC => {
            let x = arg_i32(args, 0, 0);
            let y = arg_i32(args, 1, 0);
            let r = arg_i32(args, 2, 4);
            let col = arg_opt_col(args, 3, &mut env.gfx.pen_col);
            env.gfx.circ(x, y, r, col);
            Ok(SmallRets::empty())
        }
        FN_CIRCFILL => {
            let x = arg_i32(args, 0, 0);
            let y = arg_i32(args, 1, 0);
            let r = arg_i32(args, 2, 4);
            let col = arg_opt_col(args, 3, &mut env.gfx.pen_col);
            env.gfx.circfill(x, y, r, col);
            Ok(SmallRets::empty())
        }
        FN_OVAL | FN_OVALFILL => {
            let x0 = arg_i32(args, 0, 0);
            let y0 = arg_i32(args, 1, 0);
            let x1 = arg_i32(args, 2, 0);
            let y1 = arg_i32(args, 3, 0);
            let col = arg_opt_col(args, 4, &mut env.gfx.pen_col);
            env.gfx.oval(x0, y0, x1, y1, col, id == FN_OVALFILL);
            Ok(SmallRets::empty())
        }
        FN_TRI => {
            let x0 = arg_i32(args, 0, 0);
            let y0 = arg_i32(args, 1, 0);
            let x1 = arg_i32(args, 2, 0);
            let y1 = arg_i32(args, 3, 0);
            let x2 = arg_i32(args, 4, 0);
            let y2 = arg_i32(args, 5, 0);
            let col = arg_opt_col(args, 6, &mut env.gfx.pen_col);
            env.gfx.line(x0, y0, x1, y1, col);
            env.gfx.line(x1, y1, x2, y2, col);
            env.gfx.line(x2, y2, x0, y0, col);
            Ok(SmallRets::empty())
        }
        FN_TRIFILL => {
            let x0 = arg_i32(args, 0, 0);
            let y0 = arg_i32(args, 1, 0);
            let x1 = arg_i32(args, 2, 0);
            let y1 = arg_i32(args, 3, 0);
            let x2 = arg_i32(args, 4, 0);
            let y2 = arg_i32(args, 5, 0);
            let col = arg_opt_col(args, 6, &mut env.gfx.pen_col);
            env.gfx.trifill(x0, y0, x1, y1, x2, y2, col);
            Ok(SmallRets::empty())
        }
        FN_SPR => {
            let n = arg_i32(args, 0, 0);
            let x = arg_i32(args, 1, 0);
            let y = arg_i32(args, 2, 0);
            let w = arg_i32(args, 3, 1);
            let h = arg_i32(args, 4, 1);
            let fx = args.get(5).map(|v| v.is_truthy()).unwrap_or(false);
            let fy = args.get(6).map(|v| v.is_truthy()).unwrap_or(false);
            env.gfx.spr(env.cart, n, x, y, w, h, fx, fy);
            Ok(SmallRets::empty())
        }
        FN_SSPR => {
            let sx = arg_i32(args, 0, 0);
            let sy = arg_i32(args, 1, 0);
            let sw = arg_i32(args, 2, 8);
            let sh = arg_i32(args, 3, 8);
            let dx = arg_i32(args, 4, 0);
            let dy = arg_i32(args, 5, 0);
            let dw = arg_i32(args, 6, sw);
            let dh = arg_i32(args, 7, sh);
            let fx = args.get(8).map(|v| v.is_truthy()).unwrap_or(false);
            let fy = args.get(9).map(|v| v.is_truthy()).unwrap_or(false);
            env.gfx
                .sspr(env.cart, sx, sy, sw, sh, dx, dy, dw, dh, fx, fy);
            Ok(SmallRets::empty())
        }
        FN_SGET => {
            let x = arg_i32(args, 0, 0);
            let y = arg_i32(args, 1, 0);
            let c = if x >= 0 && x < (GFX_W as i32) && y >= 0 && y < (GFX_H as i32) {
                env.cart.gfx[(y as usize) * GFX_W + (x as usize)]
            } else {
                0
            };
            Ok(SmallRets::one(Value::Num(c as f32)))
        }
        FN_SSET => {
            let x = arg_i32(args, 0, 0);
            let y = arg_i32(args, 1, 0);
            let c = arg_opt_col(args, 2, &mut env.gfx.pen_col);
            if x >= 0 && x < (GFX_W as i32) && y >= 0 && y < (GFX_H as i32) {
                env.cart.gfx[(y as usize) * GFX_W + (x as usize)] = c;
            }
            Ok(SmallRets::empty())
        }
        FN_FGET => {
            let n = arg_i32(args, 0, 0);
            let flags = if n >= 0 && n < (NUM_SPRITES as i32) {
                env.cart.gff[n as usize]
            } else {
                0
            };
            if let Some(bit_val) = args.get(1).and_then(|v| v.as_num()) {
                let bit = (bit_val as i32).clamp(0, 7) as u8;
                Ok(SmallRets::one(Value::Bool(((flags >> bit) & 1) != 0)))
            } else {
                Ok(SmallRets::one(Value::Num(flags as f32)))
            }
        }
        FN_FSET => {
            let n = arg_i32(args, 0, 0);
            if n >= 0 && n < (NUM_SPRITES as i32) {
                if args.len() >= 3 {
                    let bit = arg_i32(args, 1, 0).clamp(0, 7) as u8;
                    let on = args[2].is_truthy();
                    if on {
                        env.cart.gff[n as usize] |= 1 << bit;
                    } else {
                        env.cart.gff[n as usize] &= !(1 << bit);
                    }
                } else if args.len() == 2 {
                    env.cart.gff[n as usize] = (arg_i32(args, 1, 0) & 0xFF) as u8;
                }
            }
            Ok(SmallRets::empty())
        }
        FN_MGET => {
            let x = arg_i32(args, 0, 0);
            let y = arg_i32(args, 1, 0);
            let t = if x >= 0 && x < (MAP_W as i32) && y >= 0 && y < (MAP_H as i32) {
                env.cart.map[(y as usize) * MAP_W + (x as usize)]
            } else {
                0
            };
            Ok(SmallRets::one(Value::Num(t as f32)))
        }
        FN_MSET => {
            let x = arg_i32(args, 0, 0);
            let y = arg_i32(args, 1, 0);
            let v = (arg_i32(args, 2, 0) & 0xFF) as u8;
            if x >= 0 && x < (MAP_W as i32) && y >= 0 && y < (MAP_H as i32) {
                env.cart.map[(y as usize) * MAP_W + (x as usize)] = v;
            }
            Ok(SmallRets::empty())
        }
        FN_MAP => {
            let cel_x = arg_i32(args, 0, 0);
            let cel_y = arg_i32(args, 1, 0);
            let sx = arg_i32(args, 2, 0);
            let sy = arg_i32(args, 3, 0);
            let cel_w = arg_i32(args, 4, MAP_W as i32);
            let cel_h = arg_i32(args, 5, 32);
            let layer = (arg_i32(args, 6, 0) & 0xFF) as u8;
            env.gfx
                .draw_map(env.cart, cel_x, cel_y, sx, sy, cel_w, cel_h, layer);
            Ok(SmallRets::empty())
        }
        FN_PRINT => {
            let text = args
                .first()
                .map(|v| vm.val_to_string(v))
                .unwrap_or_default();
            let (x, y, col) = if args.len() >= 3 {
                let px = arg_i32(args, 1, env.gfx.cursor_x);
                let py = arg_i32(args, 2, env.gfx.cursor_y);
                let c = arg_opt_col(args, 3, &mut env.gfx.pen_col);
                (px, py, c)
            } else {
                let c = arg_opt_col(args, 1, &mut env.gfx.pen_col);
                (env.gfx.cursor_x, env.gfx.cursor_y, c)
            };
            let end_x = env.gfx.print_str(&text, x, y, col);
            Ok(SmallRets::one(Value::Num(end_x as f32)))
        }
        FN_CURSOR => {
            let ox = env.gfx.cursor_x;
            let oy = env.gfx.cursor_y;
            env.gfx.cursor_x = arg_i32(args, 0, 0);
            env.gfx.cursor_y = arg_i32(args, 1, 0);
            let _ = arg_opt_col(args, 2, &mut env.gfx.pen_col);
            Ok(SmallRets::two(Value::Num(ox as f32), Value::Num(oy as f32)))
        }

        // =====================================================================
        // Sound
        // =====================================================================
        FN_SFX => {
            let n = arg_i32(args, 0, 0);
            let offset = arg_i32(args, 2, 0).max(0) as usize;
            let length = arg_i32(args, 3, NOTES_PER_SFX as i32).max(1) as usize;
            env.sfx.play_sfx(n, env.cart, offset, length);
            Ok(SmallRets::empty())
        }
        FN_TONE => {
            let freq = arg_f32(args, 0, 440.0);
            let ms = arg_i32(args, 1, 80).clamp(1, 1000) as u32;
            let wave = (arg_i32(args, 2, 0) & 7) as u8;
            let vol = arg_i32(args, 3, 5).clamp(0, 7) as u8;
            env.sfx.play_tone(freq, ms, wave, vol);
            Ok(SmallRets::empty())
        }

        // =====================================================================
        // Input
        // =====================================================================
        FN_BTN | FN_BTNP => {
            let mask = if id == FN_BTN {
                env.input.btn_mask
            } else {
                env.input.btnp_mask
            };
            if let Some(i_num) = args.first().and_then(|v| v.as_num()) {
                let bit = i_num as i32;
                let pressed = if (0..6).contains(&bit) {
                    (mask & (1 << bit)) != 0
                } else {
                    false
                };
                Ok(SmallRets::one(Value::Bool(pressed)))
            } else {
                Ok(SmallRets::one(Value::Num(mask as f32)))
            }
        }
        FN_KEY | FN_KEYP => {
            let is_press = id == FN_KEYP;
            let down = if let Some(Value::Str(sid)) = args.first() {
                check_named_key(env.input, vm.get_str(*sid), is_press)
            } else {
                false
            };
            Ok(SmallRets::one(Value::Bool(down)))
        }
        FN_TOUCH => Ok(SmallRets::four(
            Value::Bool(env.input.touch_pressed),
            Value::Num(env.input.touch_vx as f32),
            Value::Num(env.input.touch_vy as f32),
            Value::Bool(env.input.touch_just_pressed),
        )),

        // =====================================================================
        // Math & Bitwise
        // =====================================================================
        FN_FLR => Ok(SmallRets::one(Value::Num(floorf(arg_f32(args, 0, 0.0))))),
        FN_CEIL => Ok(SmallRets::one(Value::Num(ceilf(arg_f32(args, 0, 0.0))))),
        FN_ABS => Ok(SmallRets::one(Value::Num(arg_f32(args, 0, 0.0).abs()))),
        FN_SGN => {
            let x = arg_f32(args, 0, 0.0);
            Ok(SmallRets::one(Value::Num(if x < 0.0 { -1.0 } else { 1.0 })))
        }
        FN_MIN => {
            let a = arg_f32(args, 0, 0.0);
            let b = arg_f32(args, 1, 0.0);
            Ok(SmallRets::one(Value::Num(a.min(b))))
        }
        FN_MAX => {
            let a = arg_f32(args, 0, 0.0);
            let b = arg_f32(args, 1, 0.0);
            Ok(SmallRets::one(Value::Num(a.max(b))))
        }
        FN_MID => {
            let mut a = arg_f32(args, 0, 0.0);
            let mut b = arg_f32(args, 1, 0.0);
            let mut c = arg_f32(args, 2, 0.0);
            if a > b {
                core::mem::swap(&mut a, &mut b);
            }
            if b > c {
                core::mem::swap(&mut b, &mut c);
            }
            if a > b {
                core::mem::swap(&mut a, &mut b);
            }
            Ok(SmallRets::one(Value::Num(b)))
        }
        FN_SQRT => Ok(SmallRets::one(Value::Num(sqrtf(
            arg_f32(args, 0, 0.0).max(0.0),
        )))),
        FN_PICO_SIN => {
            // PICO-8: turns 0..1, inverted Y (-sin(2*pi*x))
            let x = arg_f32(args, 0, 0.0);
            Ok(SmallRets::one(Value::Num(-sinf(x * 2.0 * PI))))
        }
        FN_PICO_COS => {
            let x = arg_f32(args, 0, 0.0);
            Ok(SmallRets::one(Value::Num(cosf(x * 2.0 * PI))))
        }
        FN_PICO_ATAN2 => {
            let dx = arg_f32(args, 0, 1.0);
            let dy = arg_f32(args, 1, 0.0);
            let mut turns = atan2f(-dy, dx) / (2.0 * PI);
            if turns < 0.0 {
                turns += 1.0;
            }
            Ok(SmallRets::one(Value::Num(turns)))
        }
        FN_RND => {
            if let Some(Value::Table(ref t)) = args.first() {
                let b = t.borrow();
                let n = b.len();
                if n == 0 {
                    return Ok(SmallRets::one(Value::Nil));
                }
                let idx = (vm.rng_next_u32() as usize) % n;
                return Ok(SmallRets::one(b.array[idx].clone()));
            }
            let max_v = arg_f32(args, 0, 1.0);
            let r01 = ((vm.rng_next_u32() >> 8) as f32) * (1.0 / 16_777_216.0);
            Ok(SmallRets::one(Value::Num(r01 * max_v)))
        }
        FN_SRAND => {
            let s = arg_f32(args, 0, 1.0).to_bits();
            vm.rng_seed(s);
            Ok(SmallRets::empty())
        }
        FN_BAND => Ok(SmallRets::one(Value::Num(
            (arg_i32(args, 0, 0) & arg_i32(args, 1, 0)) as f32,
        ))),
        FN_BOR => Ok(SmallRets::one(Value::Num(
            (arg_i32(args, 0, 0) | arg_i32(args, 1, 0)) as f32,
        ))),
        FN_BXOR => Ok(SmallRets::one(Value::Num(
            (arg_i32(args, 0, 0) ^ arg_i32(args, 1, 0)) as f32,
        ))),
        FN_BNOT => Ok(SmallRets::one(Value::Num((!arg_i32(args, 0, 0)) as f32))),
        FN_SHL => Ok(SmallRets::one(Value::Num(
            arg_i32(args, 0, 0)
                .wrapping_shl((arg_i32(args, 1, 0).max(0) as u32) & 31) as f32,
        ))),
        FN_SHR => Ok(SmallRets::one(Value::Num(
            ((arg_i32(args, 0, 0) as u32)
                .wrapping_shr((arg_i32(args, 1, 0).max(0) as u32) & 31) as i32)
                as f32,
        ))),

        FN_MATH_SIN => Ok(SmallRets::one(Value::Num(sinf(arg_f32(args, 0, 0.0))))),
        FN_MATH_COS => Ok(SmallRets::one(Value::Num(cosf(arg_f32(args, 0, 0.0))))),
        FN_MATH_TAN => Ok(SmallRets::one(Value::Num(tanf(arg_f32(args, 0, 0.0))))),
        FN_MATH_ASIN => Ok(SmallRets::one(Value::Num(asinf(
            arg_f32(args, 0, 0.0).clamp(-1.0, 1.0),
        )))),
        FN_MATH_ACOS => Ok(SmallRets::one(Value::Num(acosf(
            arg_f32(args, 0, 0.0).clamp(-1.0, 1.0),
        )))),
        FN_MATH_ATAN2 => {
            let y = arg_f32(args, 0, 0.0);
            let x = arg_f32(args, 1, 1.0);
            Ok(SmallRets::one(Value::Num(atan2f(y, x))))
        }
        FN_MATH_RAD => Ok(SmallRets::one(Value::Num(
            arg_f32(args, 0, 0.0) * (PI / 180.0),
        ))),
        FN_MATH_DEG => Ok(SmallRets::one(Value::Num(
            arg_f32(args, 0, 0.0) * (180.0 / PI),
        ))),
        FN_MATH_POW => Ok(SmallRets::one(Value::Num(powf(
            arg_f32(args, 0, 0.0),
            arg_f32(args, 1, 1.0),
        )))),
        FN_MATH_RANDOM => {
            let r01 = ((vm.rng_next_u32() >> 8) as f32) * (1.0 / 16_777_216.0);
            if args.is_empty() {
                Ok(SmallRets::one(Value::Num(r01)))
            } else if args.len() == 1 {
                let hi = arg_i32(args, 0, 1).max(1);
                let v = 1 + ((r01 * (hi as f32)) as i32).min(hi - 1);
                Ok(SmallRets::one(Value::Num(v as f32)))
            } else {
                let lo = arg_i32(args, 0, 1);
                let hi = arg_i32(args, 1, lo).max(lo);
                let span = (hi - lo + 1).max(1);
                let v = lo + ((r01 * (span as f32)) as i32).min(span - 1);
                Ok(SmallRets::one(Value::Num(v as f32)))
            }
        }

        // =====================================================================
        // Tables & Iterators (`add`, `del`, `deli`, `count`, `all`, `pairs`, `ipairs`)
        // =====================================================================
        FN_ADD | FN_TBL_INSERT => {
            let Some(Value::Table(ref t)) = args.first() else {
                return Ok(SmallRets::one(Value::Nil));
            };
            if id == FN_ADD {
                let val = args.get(1).cloned().unwrap_or(Value::Nil);
                if val.is_nil() {
                    return Ok(SmallRets::one(Value::Nil));
                }
                let mut b = t.borrow_mut();
                if let Some(pos) = args.get(2).and_then(|v| v.as_num()) {
                    let idx = ((pos as i32) - 1).clamp(0, b.array.len() as i32) as usize;
                    b.array.insert(idx, val.clone());
                } else {
                    b.array.push(val.clone());
                }
                Ok(SmallRets::one(val))
            } else {
                let mut b = t.borrow_mut();
                if args.len() >= 3 {
                    let idx = (arg_i32(args, 1, 1) - 1).clamp(0, b.array.len() as i32) as usize;
                    b.array.insert(idx, args[2].clone());
                } else if args.len() == 2 {
                    b.array.push(args[1].clone());
                }
                Ok(SmallRets::empty())
            }
        }
        FN_DEL => {
            let Some(Value::Table(ref t)) = args.first() else {
                return Ok(SmallRets::one(Value::Nil));
            };
            let Some(target) = args.get(1) else {
                return Ok(SmallRets::one(Value::Nil));
            };
            let mut b = t.borrow_mut();
            for i in 0..b.array.len() {
                if b.array[i].raw_eq(target) {
                    let removed = b.array.remove(i);
                    return Ok(SmallRets::one(removed));
                }
            }
            Ok(SmallRets::one(Value::Nil))
        }
        FN_DELI | FN_TBL_REMOVE => {
            let Some(Value::Table(ref t)) = args.first() else {
                return Ok(SmallRets::one(Value::Nil));
            };
            let mut b = t.borrow_mut();
            if b.array.is_empty() {
                return Ok(SmallRets::one(Value::Nil));
            }
            let idx1 = args
                .get(1)
                .and_then(|v| v.as_num())
                .map(|n| n as i32)
                .unwrap_or(b.array.len() as i32);
            if idx1 >= 1 && (idx1 as usize) <= b.array.len() {
                let removed = b.array.remove((idx1 - 1) as usize);
                Ok(SmallRets::one(removed))
            } else {
                Ok(SmallRets::one(Value::Nil))
            }
        }
        FN_COUNT => {
            let Some(Value::Table(ref t)) = args.first() else {
                return Ok(SmallRets::one(Value::Num(0.0)));
            };
            let b = t.borrow();
            if let Some(val) = args.get(1) {
                if !val.is_nil() {
                    let c = b.array.iter().filter(|x| x.raw_eq(val)).count();
                    return Ok(SmallRets::one(Value::Num(c as f32)));
                }
            }
            Ok(SmallRets::one(Value::Num(b.len() as f32)))
        }
        FN_ALL => {
            // Deletion-safe PICO-8 `all(t)` iterator!
            // State table stores: array[0] = target table, array[1] = next 1-based idx, array[2] = prev value
            let st = vm.new_table(3);
            if let Some(Value::Table(ref t)) = args.first() {
                let mut sb = st.borrow_mut();
                sb.array.push(Value::Table(Rc::clone(t)));
                sb.array.push(Value::Num(0.0));
                sb.array.push(Value::Nil);
            }
            Ok(SmallRets::three(
                Value::Native(FN_ALL_NEXT),
                Value::Table(st),
                Value::Nil,
            ))
        }
        FN_ALL_NEXT => {
            let Some(Value::Table(ref st)) = args.first() else {
                return Ok(SmallRets::one(Value::Nil));
            };
            let mut sb = st.borrow_mut();
            if sb.array.len() < 3 {
                return Ok(SmallRets::one(Value::Nil));
            }
            let Value::Table(target) = sb.array[0].clone() else {
                return Ok(SmallRets::one(Value::Nil));
            };
            let mut idx = sb.array[1].as_num().unwrap_or(0.0) as usize;
            let prev = sb.array[2].clone();
            let tb = target.borrow();
            if idx == 0 {
                idx = 1;
            } else if idx <= tb.array.len() && tb.array[idx - 1].raw_eq(&prev) {
                idx += 1;
            }
            while idx <= tb.array.len() {
                let v = &tb.array[idx - 1];
                if !v.is_nil() {
                    let out = v.clone();
                    drop(tb);
                    sb.array[1] = Value::Num(idx as f32);
                    sb.array[2] = out.clone();
                    return Ok(SmallRets::one(out));
                }
                idx += 1;
            }
            Ok(SmallRets::one(Value::Nil))
        }
        FN_FOREACH => {
            if let (Some(Value::Table(t)), Some(func)) = (args.first().cloned(), args.get(1).cloned())
            {
                let snapshot: Vec<Value> = t.borrow().array.clone();
                for item in snapshot {
                    if !item.is_nil() {
                        let _ = vm.call_function_sync(func.clone(), &[item], 0, env)?;
                    }
                }
            }
            Ok(SmallRets::empty())
        }
        FN_IPAIRS => {
            let t = args.first().cloned().unwrap_or(Value::Nil);
            Ok(SmallRets::three(
                Value::Native(FN_INEXT),
                t,
                Value::Num(0.0),
            ))
        }
        FN_INEXT => {
            let Some(Value::Table(ref t)) = args.first() else {
                return Ok(SmallRets::one(Value::Nil));
            };
            let cur = arg_i32(args, 1, 0) + 1;
            let b = t.borrow();
            if cur >= 1 && (cur as usize) <= b.array.len() {
                let v = b.array[(cur - 1) as usize].clone();
                if !v.is_nil() {
                    return Ok(SmallRets::two(Value::Num(cur as f32), v));
                }
            }
            Ok(SmallRets::one(Value::Nil))
        }
        FN_PAIRS => {
            let t = args.first().cloned().unwrap_or(Value::Nil);
            Ok(SmallRets::three(Value::Native(FN_NEXT), t, Value::Nil))
        }
        FN_NEXT => {
            let Some(Value::Table(ref t)) = args.first() else {
                return Ok(SmallRets::one(Value::Nil));
            };
            let key = args.get(1).cloned().unwrap_or(Value::Nil);
            let b = t.borrow();
            // Order: 1..array.len(), then fields, then other
            if key.is_nil() {
                for (i, v) in b.array.iter().enumerate() {
                    if !v.is_nil() {
                        return Ok(SmallRets::two(Value::Num((i + 1) as f32), v.clone()));
                    }
                }
                if let Some((sym, v)) = b.fields.first() {
                    return Ok(SmallRets::two(Value::Str(*sym), v.clone()));
                }
                if let Some((k, v)) = b.other.first() {
                    return Ok(SmallRets::two(k.clone(), v.clone()));
                }
                return Ok(SmallRets::one(Value::Nil));
            }
            if let Value::Num(n) = key {
                let i = n as i32;
                if (i as f32) == n && i >= 1 && (i as usize) <= b.array.len() {
                    for j in (i as usize)..b.array.len() {
                        if !b.array[j].is_nil() {
                            return Ok(SmallRets::two(
                                Value::Num((j + 1) as f32),
                                b.array[j].clone(),
                            ));
                        }
                    }
                    if let Some((sym, v)) = b.fields.first() {
                        return Ok(SmallRets::two(Value::Str(*sym), v.clone()));
                    }
                    if let Some((k, v)) = b.other.first() {
                        return Ok(SmallRets::two(k.clone(), v.clone()));
                    }
                    return Ok(SmallRets::one(Value::Nil));
                }
            }
            if let Value::Str(sym) = key {
                for (i, (ks, _)) in b.fields.iter().enumerate() {
                    if *ks == sym {
                        if i + 1 < b.fields.len() {
                            let (ns, nv) = &b.fields[i + 1];
                            return Ok(SmallRets::two(Value::Str(*ns), nv.clone()));
                        }
                        if let Some((k, v)) = b.other.first() {
                            return Ok(SmallRets::two(k.clone(), v.clone()));
                        }
                        return Ok(SmallRets::one(Value::Nil));
                    }
                }
            }
            for (i, (k, _)) in b.other.iter().enumerate() {
                if k.raw_eq(&key) {
                    if i + 1 < b.other.len() {
                        let (nk, nv) = &b.other[i + 1];
                        return Ok(SmallRets::two(nk.clone(), nv.clone()));
                    }
                    return Ok(SmallRets::one(Value::Nil));
                }
            }
            Ok(SmallRets::one(Value::Nil))
        }
        FN_TBL_CONCAT => {
            let Some(Value::Table(ref t)) = args.first() else {
                let empty = vm.intern("");
                return Ok(SmallRets::one(Value::Str(empty)));
            };
            let sep = args
                .get(1)
                .map(|v| vm.val_to_string(v))
                .unwrap_or_default();
            let b = t.borrow();
            let n = b.len();
            let i0 = (arg_i32(args, 2, 1) - 1).max(0) as usize;
            let i1 = (arg_i32(args, 3, n as i32)).max(0) as usize;
            let mut out = String::new();
            for idx in i0..i1.min(n) {
                if idx > i0 {
                    out.push_str(&sep);
                }
                out.push_str(&vm.val_to_string(&b.array[idx]));
            }
            let sym = vm.intern(&out);
            Ok(SmallRets::one(Value::Str(sym)))
        }

        // =====================================================================
        // Strings & System
        // =====================================================================
        FN_SUB => {
            let s = args.first().map(|v| vm.val_to_string(v)).unwrap_or_default();
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len() as i32;
            if len == 0 {
                let empty = vm.intern("");
                return Ok(SmallRets::one(Value::Str(empty)));
            }
            let mut i = arg_i32(args, 1, 1);
            let mut j = if let Some(jv) = args.get(2) {
                if jv.is_nil() {
                    i
                } else {
                    jv.as_num().map(|n| n as i32).unwrap_or(len)
                }
            } else {
                len
            };
            if i < 0 {
                i = len + 1 + i;
            }
            if j < 0 {
                j = len + 1 + j;
            }
            i = i.max(1);
            j = j.min(len);
            let res: String = if i <= j {
                chars[(i - 1) as usize..=(j - 1) as usize].iter().collect()
            } else {
                String::new()
            };
            let sym = vm.intern(&res);
            Ok(SmallRets::one(Value::Str(sym)))
        }
        FN_CHR => {
            let mut out = String::new();
            for a in args {
                if let Some(n) = a.as_num() {
                    let b = (n as i32).clamp(0, 127) as u8;
                    out.push(b as char);
                }
            }
            let sym = vm.intern(&out);
            Ok(SmallRets::one(Value::Str(sym)))
        }
        FN_ORD => {
            let s = args.first().map(|v| vm.val_to_string(v)).unwrap_or_default();
            let idx = (arg_i32(args, 1, 1) - 1).max(0) as usize;
            if let Some(&b) = s.as_bytes().get(idx) {
                Ok(SmallRets::one(Value::Num(b as f32)))
            } else {
                Ok(SmallRets::one(Value::Nil))
            }
        }
        FN_SPLIT => {
            let s = args.first().map(|v| vm.val_to_string(v)).unwrap_or_default();
            let sep = match args.get(1) {
                Some(Value::Str(id)) => vm.get_str(*id).to_string(),
                _ => String::from(","),
            };
            let conv = args.get(2).map(|v| v.is_truthy()).unwrap_or(true);
            let tbl = vm.new_table(8);
            for part in s.split(sep.as_str()) {
                if conv {
                    if let Ok(n) = part.trim().parse::<f32>() {
                        tbl.borrow_mut().array.push(Value::Num(n));
                        continue;
                    }
                }
                let sym = vm.intern(part);
                tbl.borrow_mut().array.push(Value::Str(sym));
            }
            Ok(SmallRets::one(Value::Table(tbl)))
        }
        FN_STR_LEN => {
            let s = args.first().map(|v| vm.val_to_string(v)).unwrap_or_default();
            Ok(SmallRets::one(Value::Num(s.len() as f32)))
        }
        FN_STR_UPPER => {
            let s = args
                .first()
                .map(|v| vm.val_to_string(v).to_ascii_uppercase())
                .unwrap_or_default();
            let sym = vm.intern(&s);
            Ok(SmallRets::one(Value::Str(sym)))
        }
        FN_STR_LOWER => {
            let s = args
                .first()
                .map(|v| vm.val_to_string(v).to_ascii_lowercase())
                .unwrap_or_default();
            let sym = vm.intern(&s);
            Ok(SmallRets::one(Value::Str(sym)))
        }
        FN_STR_REP => {
            let s = args.first().map(|v| vm.val_to_string(v)).unwrap_or_default();
            let n = arg_i32(args, 1, 0).clamp(0, 1024) as usize;
            let sym = vm.intern(&s.repeat(n));
            Ok(SmallRets::one(Value::Str(sym)))
        }
        FN_STR_FIND => {
            let s = args.first().map(|v| vm.val_to_string(v)).unwrap_or_default();
            let pat = args.get(1).map(|v| vm.val_to_string(v)).unwrap_or_default();
            let start = (arg_i32(args, 2, 1) - 1).max(0) as usize;
            if start <= s.len() {
                if let Some(rel) = s[start..].find(&pat) {
                    let b0 = start + rel + 1;
                    let b1 = start + rel + pat.len();
                    return Ok(SmallRets::two(
                        Value::Num(b0 as f32),
                        Value::Num(b1 as f32),
                    ));
                }
            }
            Ok(SmallRets::one(Value::Nil))
        }
        FN_STR_FORMAT => {
            let fmt_s = args.first().map(|v| vm.val_to_string(v)).unwrap_or_default();
            let mut out = String::new();
            let bytes = fmt_s.as_bytes();
            let mut i = 0;
            let mut a_idx = 1;
            while i < bytes.len() {
                if bytes[i] == b'%' && i + 1 < bytes.len() {
                    i += 1;
                    if bytes[i] == b'%' {
                        out.push('%');
                        i += 1;
                        continue;
                    }
                    // Optional zero-pad width e.g. `%02d`, `%04x`
                    let zero_pad = bytes[i] == b'0';
                    if zero_pad {
                        i += 1;
                    }
                    let mut width = 0usize;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        width = width * 10 + (bytes[i] - b'0') as usize;
                        i += 1;
                    }
                    if i < bytes.len() && bytes[i] == b'.' {
                        i += 1;
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                    let spec = if i < bytes.len() { bytes[i] } else { b's' };
                    i += 1;
                    let av = args.get(a_idx).cloned().unwrap_or(Value::Nil);
                    a_idx += 1;
                    let formatted = match spec {
                        b'd' | b'i' => format!("{}", av.as_num().unwrap_or(0.0) as i32),
                        b'x' => format!("{:x}", av.as_num().unwrap_or(0.0) as u32),
                        b'X' => format!("{:X}", av.as_num().unwrap_or(0.0) as u32),
                        b'f' => format_num(av.as_num().unwrap_or(0.0)),
                        _ => vm.val_to_string(&av),
                    };
                    if width > formatted.len() {
                        let pad_ch = if zero_pad { '0' } else { ' ' };
                        for _ in 0..(width - formatted.len()) {
                            out.push(pad_ch);
                        }
                    }
                    out.push_str(&formatted);
                } else {
                    let ch = fmt_s[i..].chars().next().unwrap_or('?');
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            let sym = vm.intern(&out);
            Ok(SmallRets::one(Value::Str(sym)))
        }

        FN_TOSTR => {
            let v = args.first().cloned().unwrap_or(Value::Nil);
            let hex = args.get(1).map(|x| x.is_truthy()).unwrap_or(false);
            let s = if hex {
                if let Value::Num(n) = v {
                    format!("0x{:04x}", n as i32 as u16)
                } else {
                    vm.val_to_string(&v)
                }
            } else {
                vm.val_to_string(&v)
            };
            let sym = vm.intern(&s);
            Ok(SmallRets::one(Value::Str(sym)))
        }
        FN_TONUM => {
            let res = match args.first() {
                Some(Value::Num(n)) => Value::Num(*n),
                Some(Value::Bool(b)) => Value::Num(if *b { 1.0 } else { 0.0 }),
                Some(Value::Str(id)) => {
                    let s = vm.get_str(*id).trim();
                    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                        u32::from_str_radix(hex, 16)
                            .map(|u| Value::Num(u as f32))
                            .unwrap_or(Value::Nil)
                    } else {
                        s.parse::<f32>().map(Value::Num).unwrap_or(Value::Nil)
                    }
                }
                _ => Value::Nil,
            };
            Ok(SmallRets::one(res))
        }
        FN_TYPE => {
            let tn = args.first().map(|v| v.type_name()).unwrap_or("nil");
            let sym = vm.intern(tn);
            Ok(SmallRets::one(Value::Str(sym)))
        }
        FN_TIME => {
            let elapsed = ((time_us() - env.stats.start_us).max(0) as f64) * 1e-6;
            Ok(SmallRets::one(Value::Num(elapsed as f32)))
        }
        FN_STAT => {
            let id = arg_i32(args, 0, 0);
            let v = match id {
                0 => {
                    let free_sram = mem::free_size(MEM_CAP_INTERNAL);
                    let free_psram = mem::free_size(MEM_CAP_PSRAM);
                    ((free_sram + free_psram) / 1024) as f32
                }
                1 => env.stats.last_cpu_ratio,
                7 => env.stats.actual_fps as f32,
                8 => env.stats.target_fps as f32,
                32 => env.input.touch_vx as f32,
                33 => env.input.touch_vy as f32,
                34 => {
                    if env.input.touch_pressed {
                        1.0
                    } else {
                        0.0
                    }
                }
                _ => 0.0,
            };
            Ok(SmallRets::one(Value::Num(v)))
        }
        FN_PRINTH => {
            let msg = args.first().map(|v| vm.val_to_string(v)).unwrap_or_default();
            log_str(&format!("[jelly] {}", msg));
            Ok(SmallRets::empty())
        }
        FN_ASSERT => {
            let cond = args.first().cloned().unwrap_or(Value::Nil);
            if !cond.is_truthy() {
                let msg = args
                    .get(1)
                    .map(|v| vm.val_to_string(v))
                    .unwrap_or_else(|| String::from("assertion failed!"));
                return Err(msg);
            }
            Ok(SmallRets::one(cond))
        }
        FN_ERROR => {
            let msg = args
                .first()
                .map(|v| vm.val_to_string(v))
                .unwrap_or_else(|| String::from("error"));
            Err(msg)
        }
        FN_PCALL => {
            let Some(callee) = args.first().cloned() else {
                let sym = vm.intern("missing function");
                return Ok(SmallRets::two(Value::Bool(false), Value::Str(sym)));
            };
            match vm.call_function_sync(callee, &args[1..], 2, env) {
                Ok(rets) => {
                    let r0 = rets.first().cloned().unwrap_or(Value::Nil);
                    let r1 = rets.get(1).cloned().unwrap_or(Value::Nil);
                    Ok(SmallRets::three(Value::Bool(true), r0, r1))
                }
                Err(err) => {
                    let sym = vm.intern(&err);
                    Ok(SmallRets::two(Value::Bool(false), Value::Str(sym)))
                }
            }
        }
        FN_SETMETATABLE => {
            let Some(Value::Table(ref t)) = args.first() else {
                return Err(String::from("setmetatable expects table"));
            };
            match args.get(1) {
                Some(Value::Table(ref mt)) => t.borrow_mut().metatable = Some(Rc::clone(mt)),
                Some(Value::Nil) | None => t.borrow_mut().metatable = None,
                _ => return Err(String::from("metatable must be table or nil")),
            }
            Ok(SmallRets::one(Value::Table(Rc::clone(t))))
        }
        FN_GETMETATABLE => {
            if let Some(Value::Table(ref t)) = args.first() {
                if let Some(ref mt) = t.borrow().metatable {
                    return Ok(SmallRets::one(Value::Table(Rc::clone(mt))));
                }
            }
            Ok(SmallRets::one(Value::Nil))
        }
        FN_RAWGET => {
            if let (Some(Value::Table(ref t)), Some(k)) = (args.first(), args.get(1)) {
                return Ok(SmallRets::one(t.borrow().get_raw(k).unwrap_or(Value::Nil)));
            }
            Ok(SmallRets::one(Value::Nil))
        }
        FN_RAWSET => {
            if let (Some(Value::Table(ref t)), Some(k), Some(v)) =
                (args.first(), args.get(1), args.get(2))
            {
                t.borrow_mut().set(k.clone(), v.clone());
                return Ok(SmallRets::one(Value::Table(Rc::clone(t))));
            }
            Ok(SmallRets::one(Value::Nil))
        }
        FN_CARTDATA => {
            let id = args.first().map(|v| vm.val_to_string(v)).unwrap_or_default();
            let ok = env.cartdata.open(&id);
            Ok(SmallRets::one(Value::Bool(ok)))
        }
        FN_DGET => {
            let idx = arg_i32(args, 0, 0);
            let v = if (0..64).contains(&idx) {
                env.cartdata.slots[idx as usize]
            } else {
                0.0
            };
            Ok(SmallRets::one(Value::Num(v)))
        }
        FN_DSET => {
            let idx = arg_i32(args, 0, 0);
            let val = arg_f32(args, 1, 0.0);
            if (0..64).contains(&idx) {
                env.cartdata.slots[idx as usize] = val;
                env.cartdata.dirty = true;
            }
            Ok(SmallRets::empty())
        }
        _ => Ok(SmallRets::empty()),
    }
}

fn check_named_key(inp: &crate::lua::InputState, name: &str, pressed: bool) -> bool {
    let nav = if pressed {
        &inp.nav_pressed
    } else {
        &inp.nav_down
    };
    let keys = if pressed {
        &inp.keys_pressed
    } else {
        &inp.keys_down
    };
    if name.len() == 1 {
        let b = name.as_bytes()[0].to_ascii_lowercase();
        if (b as usize) < keys.len() {
            return keys[b as usize];
        }
        return false;
    }
    match name {
        "left" => nav[0],
        "right" => nav[1],
        "up" => nav[2],
        "down" => nav[3],
        "shift" => nav[4],
        "ctrl" => nav[5],
        "alt" => nav[6],
        "tab" => nav[7] || keys[b'\t' as usize],
        "space" => keys[b' ' as usize],
        "enter" | "return" => keys[b'\n' as usize] || keys[b'\r' as usize],
        _ => false,
    }
}
