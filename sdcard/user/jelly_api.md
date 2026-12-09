# Jelly Fantasy Console - Lua API & Cartridge Reference

Jelly (`jelly.elf`) is a 60 FPS 256-color fantasy console and Lua game
runtime built for the ESP32-P4 Cyberdeck (inspired by PICO-8 and Playdate).
A single `.jelly` text file bundles your Lua source code, 256-color sprite
sheet, sprite flags, tilemap, and chiptune sound effects.

---

## 1. Quick Start & Cyberdeck Workflow

### Launching a Cartridge
From the LazyBox terminal:
```sh
jelly run test.jelly
jelly user/test.jelly
```
Reading this manual on the Cyberdeck:
```sh
cat user/jelly_api.md
```
(`n` or `Right` = next page, `b` or `Left` = previous page, `q` = quit)

### Multi-Tab Single-File Editing (`jelly` + `vim` + `paint`)
Jelly has no cluttered internal IDE. Instead, all tools operate seamlessly
on the same `.jelly` file across Cyberdeck tabs without overwriting each
other's sections:

1. **In-Game `Esc` Context Menu (`jelly.elf`)**
   Press `Esc` while a game is running to pause and open the overlay menu:
   - `1. RESUME` - continue playing
   - `2. EDIT CODE (VIM)` - open/focus `__lua__` code in `vim`
   - `3. EDIT GFX (PAINT)` - open/focus `128x128` sprite sheet in `paint`
   - `4. EDIT MAP (SOON)` - placeholder for future map editor
   - `5. EDIT SFX (SOON)` - placeholder for future SFX editor
   - `6. RESTART` - reload `.jelly` from SD card and restart
   - `7. EXIT` - close `jelly`

2. **Editing Code in `vim`** (`vim user/test.jelly`)
   - Opens **only** the `__lua__` section with Lua + Jelly syntax colors.
   - `:w` merges your Lua code back into the `.jelly` file while keeping
     `__gfx8__`/`__gfx__`, `__gff__`, `__map__`, and `__sfx__` untouched.
   - `:run` (or `:jelly`) saves and switches straight to the running game.
   - `:gfx` (or `:paint`) saves and switches to `paint` on the same cart.
   - `:raw` toggles raw full-file editing mode.

3. **Editing Sprites in `paint`** (`paint user/test.jelly`)
   - Opens the `128x128` 256-color sprite sheet (`256` sprites of `8x8` px).
   - Color `0` is transparent (checkerboard); color `240` is pure opaque
     black (`#000000`).
   - Left inspector panel shows `SPR #000..#255`, live `4x`/`2x` preview,
     `8` clickable sprite flag bits (`0..7`), `[SHEET 2X / ZOOM 12X]`,
     `[<SPR]` / `[SPR>]` (`<` and `>` keys), `[CODE (VIM)]`, and
     `[RUN JELLY >]`.
   - `SAV` (`S` key) merges `__gfx8__`/`__gfx__` and `__gff__` into the
     `.jelly` file while keeping `__lua__`, `__map__`, and `__sfx__` intact.

4. **Auto-Freeze & Auto-Restart**
   - When the `jelly` tab loses focus (`Alt+W/E/R/T/Y`, top tab bar touch,
     or jumping to `vim`/`paint`), audio stops and the process freezes at
     `0%` CPU.
   - When you switch back to the `jelly` tab:
     - If the `.jelly` file changed on SD card -> **auto-restarts** at 60 FPS.
     - If unchanged -> stays paused on the `Esc` menu.

---

## 2. `.jelly` Cartridge File Format

A `.jelly` (or `.p8`-compatible) file is a plain UTF-8 text file divided
into tagged sections:

```text
jelly-8 cartridge // p4-cyberdeck
version 1
__lua__
-- Lua source code goes here
__gfx8__
-- Up to 128 lines x 256 hex chars (2 hex digits/pixel: 00..ff, 256 colors)
__gfx__
-- Optional legacy 4-bit format: 128 lines x 128 hex chars (0..f, 16 colors)
__gff__
-- 2 lines x 256 hex chars (256 sprite flag bytes, 2 hex digits each)
__map__
-- Up to 64 lines x 256 hex chars (128x64 tilemap, 2 hex digits per tile ID)
__sfx__
-- Up to 64 lines (1 SFX per line):
-- [editor:2][speed:2][loop_start:2][loop_end:2] + 32 notes x 5 hex digits
-- Each note: [pitch:2 (00..3f)][waveform:1 (0..7)][vol:1 (0..7)][fx:1 (0..5)]
```

---

## 3. Game Loop Callbacks & Lua Dialect

Define any combination of these global callbacks in `__lua__`:

- `function _init()`
  Called once when the cartridge starts or restarts.
- `function _update60()`
  Called 60 times per second (`60 Hz` fixed timestep). Recommended for
  smooth 60 FPS games.
- `function _update()`
  Fallback `30 Hz` update callback (used only if `_update60` is not defined).
- `function _draw()`
  Called once per rendered frame after `_update60()` / `_update()`.

### Supported Lua Features
- Standard Lua 5.x control flow: `if/elseif/else/end`, `while`, `repeat/until`,
  numeric `for i=a,b,step`, generic `for k,v in ...`, `break`, `return`.
- First-class functions, lexical closures (upvalues), multiple return values,
  method calls (`obj:step(dt)`), and metatables (`__index`, `__newindex`,
  `__tostring`, `__add`, `__sub`, `__mul`, `__div`, `__eq`, `__lt`, `__le`).
- PICO-8 shorthand compound operators: `+=`, `-=`, `*=`, `/=`, `%=`, `..=`,
  `!=` (alias for `~=`), and `//` single-line comments alongside `--` and
  `--[[ ... ]]`.

---

## 4. Display Modes & 256-Color Palette

### Screen Resolution
- `res([mode]) -> w, h`
  Queries or switches the virtual framebuffer resolution (hardware-scaled to
  the `480x280` workspace via 80 MHz SPI DMA):
  - `0` (**default**): `160x100` widescreen (16:10, crisp pixel-art scale)
  - `1`: `128x128` classic PICO-8 square aspect ratio (centered)
  - `2`: `320x200` hi-res mode
- `sw() -> w`
  Returns current virtual screen width (`160`, `128`, or `320`).
- `sh() -> h`
  Returns current virtual screen height (`100`, `128`, or `200`).

### Default 256-Color Palette (`0..255`)
Shared identically between `jelly` and `paint`:
- `0..15` - Classic 16 base colors:
  - `0` Deep Black (`#070A10`, transparent in `spr`/`sspr`/`map` by default)
  - `1` Dark Navy (`#1D2B53`)    `9`  Orange (`#FFA300`)
  - `2` Burgundy (`#7E2553`)     `10` Yellow (`#FFEC27`)
  - `3` Dark Green (`#008751`)   `11` Cyber Neon Green (`#00F59B`)
  - `4` Rust Brown (`#AB5236`)   `12` Cyan Blue (`#29ADFF`)
  - `5` Dark Gray (`#5F574F`)    `13` Lavender (`#83769C`)
  - `6` Silver (`#C2C3C7`)       `14` Pink (`#FF77A8`)
  - `7` Warm White (`#FFF1E8`)   `15` Peach (`#FFCCAA`)
  - `8` Cyber Red (`#FF004D`)
- `16..239` - 14x16 HSV shade, pure hue, pastel tint, and muted tone grid.
- `240..254` - 15-step grayscale ramp (`240` = `#000000` **opaque black**,
  `254` = `#FFFFFF` pure white).
- `255` - Ice White (`#E0E8F0`).

### Palette, Camera & Clipping Functions
- `color([c]) -> prev_c`
  Sets default drawing pen color (`0..255`, default `6`) and returns previous.
- `pal()`
  Resets all draw/display palette remappings and transparency defaults.
- `pal(c0, c1, [p])`
  Remaps color `c0` to `c1`:
  - `p = 0` (default): draw-time remap (affects subsequent draw calls).
  - `p = 1`: screen/display palette remap (affects entire frame at blit time).
- `pal(tbl, [p])`
  Batch-remaps colors from a table `{ [c0] = c1, ... }`.
- `palt()`
  Resets sprite transparency so only color `0` is transparent.
- `palt(col, is_transparent)`
  Marks palette index `col` (`0..255`) as transparent (`true`) or opaque
  (`false`) during `spr()`, `sspr()`, and `map()`.
  Tip: `palt(0, false)` makes color `0` opaque; or paint opaque black pixels
  in `paint` using color `240` (`#000000`).
- `palt(bitmask16)`
  Sets transparency for colors `0..15` using a 16-bit mask (bit 15 = color 0,
  PICO-8 compatible).
- `rgb(idx, r, g, b)`
  Defines custom 24-bit RGB color (`0..255` per channel) for palette slot `idx`.
- `camera([x, y]) -> prev_x, prev_y`
  Sets camera offset subtracted from all world drawing coordinates `(x - cam_x,
  y - cam_y)`. Call `camera()` to reset to `(0, 0)`.
- `clip([x, y, w, h])`
  Restricts rendering to screen rectangle `(x, y, w, h)`. Call `clip()` with
  no arguments to reset to the full screen.

---

## 5. Graphics Primitives & Text

All `[col]` arguments are optional; when omitted, the active `color()` pen is
used (passing `col` also updates the active pen color).

- `cls([col])`
  Clears the screen buffer to `col` (default `0`) and resets text cursor to
  `(0, 0)`.
- `pset(x, y, [col])`
  Draws a single pixel at `(x, y)`.
- `pget(x, y) -> col`
  Reads the palette index at `(x, y)` (camera-relative; returns `0` if out of
  bounds).
- `line(x0, y0, x1, y1, [col])`
  Draws a line from `(x0, y0)` to `(x1, y1)`.
- `line(x1, y1, [col])` / `line()`
  Continues a polyline from the previous `line` endpoint; `line()` clears the
  saved endpoint.
- `rect(x0, y0, x1, y1, [col])`
  Draws an unfilled rectangle (inclusive coordinates).
- `rectfill(x0, y0, x1, y1, [col])`
  Draws a filled rectangle (inclusive coordinates).
- `circ(x, y, [r], [col])`
  Draws an unfilled circle centered at `(x, y)` with radius `r` (default `4`).
- `circfill(x, y, [r], [col])`
  Draws a filled circle centered at `(x, y)` with radius `r`.
- `oval(x0, y0, x1, y1, [col])`
  Draws an ellipse outline bounded by `(x0, y0)..(x1, y1)`.
- `ovalfill(x0, y0, x1, y1, [col])`
  Draws a filled ellipse bounded by `(x0, y0)..(x1, y1)`.
- `tri(x0, y0, x1, y1, x2, y2, [col])`
  Draws a triangle outline through 3 vertices.
- `trifill(x0, y0, x1, y1, x2, y2, [col])`
  Draws a flat-shaded filled triangle through 3 vertices.
- `print(str, x, y, [col]) -> right_x`
  Renders built-in `4x6` pixel font (`4px` advance per char, `6px` line step)
  at `(x, y)` and returns the ending `x` coordinate.
- `print(str, [col]) -> right_x`
  Prints at the current text cursor and advances cursor `y` by `6` pixels.
- `cursor([x, y], [col]) -> prev_x, prev_y`
  Sets the text cursor position for `print(str)`.

---

## 6. Sprites, Flags & Tilemap

The sprite sheet is `128x128` pixels arranged as `16x16 = 256` tiles of `8x8`
pixels (`n = 0..255`, where `sx = (n % 16) * 8`, `sy = flr(n / 16) * 8`).

- `spr(n, x, y, [w, h], [flip_x], [flip_y])`
  Draws sprite `n` (`0..255`) at `(x, y)`.
  - `w, h` (default `1, 1`): width and height in `8x8` tiles (e.g. `2, 2`
    draws a `16x16` composite sprite).
  - `flip_x, flip_y` (booleans): mirror horizontally and/or vertically.
- `sspr(sx, sy, sw, sh, dx, dy, [dw, dh], [flip_x], [flip_y])`
  Stretches/blits any source rectangle `(sx, sy, sw, sh)` from the `128x128`
  sprite sheet onto destination rectangle `(dx, dy, dw, dh)`.
- `sget(x, y) -> col`
  Reads pixel color (`0..255`) at `(x, y)` from the sprite sheet (`0..127`).
- `sset(x, y, [col])`
  Writes pixel color to `(x, y)` in the in-memory sprite sheet at runtime.
- `fget(n, [bit]) -> flags_or_bool`
  Reads sprite `n`'s 8-bit flags (`__gff__`):
  - `fget(n)` returns the full byte (`0..255`).
  - `fget(n, bit)` (`bit = 0..7`) returns `true` or `false`.
- `fset(n, [bit], val)`
  Modifies sprite `n`'s flags in memory:
  - `fset(n, byte_val)` sets all 8 bits (`0..255`).
  - `fset(n, bit, bool_val)` sets or clears a single flag bit (`0..7`).
- `map([cel_x, cel_y], [sx, sy], [cel_w, cel_h], [layer])`
  Draws tiles from the `128x64` tilemap (`__map__`) starting at map cell
  `(cel_x, cel_y)` onto screen position `(sx, sy)` for `(cel_w, cel_h)` cells.
  - Tile `0` is skipped as empty space.
  - If `layer != 0`, only tiles whose sprite flags satisfy
    `band(fget(tile), layer) == layer` are drawn.
- `mget(cx, cy) -> tile_id`
  Returns tile sprite ID (`0..255`) at map cell `(cx, cy)` (`0..127, 0..63`).
- `mset(cx, cy, tile_id)`
  Sets map cell `(cx, cy)` to `tile_id` (`0..255`) in memory.

---

## 7. Sound Effects & Procedural Synth

Jelly synthesizes audio at `22,050 Hz` over I2S (`ES8311` codec + speaker/3.5mm
jack). Audio automatically mutes whenever the `jelly` tab is unfocused or
paused.

- `sfx(n, [channel], [offset], [length])`
  Plays cartridge SFX slot `n` (`0..63`) starting at note `offset` (`0..31`)
  for `length` notes (default `32`).
  - `sfx(-1)` stops active sound playback.
- `tone(freq_hz, [duration_ms], [waveform], [volume])`
  Synthesizes an immediate procedural tone without needing an `__sfx__` entry!
  - `freq_hz`: frequency in Hz (e.g. `440`, `880`, `220.5`).
  - `duration_ms`: `1..1000` ms (default `80`).
  - `waveform` (`0..7`, default `0`):
    - `0` Triangle    `4` Pulse (narrow)
    - `1` Tilted Saw  `5` Organ
    - `2` Sawtooth    `6` White Noise / Drum
    - `3` Square      `7` Phaser / Detuned
  - `volume`: `0..7` (default `5`).

### `__sfx__` Note Effect Codes (`0..5`)
When authoring `__sfx__` lines (`[pitch:2][wave:1][vol:1][fx:1]`):
- `0` None       `3` Drop (pitch sweeps down to zero)
- `1` Slide      `4` Fade In
- `2` Vibrato    `5` Fade Out

---

## 8. Input: Buttons, Keyboard & Touchscreen

### Virtual Gamepad (`btn` / `btnp`)
- `btn([i]) -> bool_or_mask`
  Returns `true` while button `i` (`0..5`) is held down. With no arguments,
  returns the 6-bit pressed bitmask (`0..63`).
- `btnp([i]) -> bool_or_mask`
  Returns `true` on the initial press frame of button `i` (with auto-repeat:
  `15` frame delay, then every `4` frames).

| ID | Button | Default Physical Keys (plus rear `L4`/`R4` if mapped) |
| :- | :----- | :---------------------------------------------------- |
| `0` | Left  | `Left Arrow`, `A` |
| `1` | Right | `Right Arrow`, `D` |
| `2` | Up    | `Up Arrow`, `W` |
| `3` | Down  | `Down Arrow`, `S` |
| `4` | `O` (Action 1) | `Z`, `C`, `N`, `Space`, `K`, `L` |
| `5` | `X` (Action 2) | `X`, `V`, `M`, `Enter`, `J` |

*(Note: Rear tactile buttons `L4` on `GPIO 3` and `R4` on `GPIO 4` emit the
keys configured in `/sdcard/user/config.ini`, e.g. `l4 = z`, `r4 = x`.)*

### Direct Keyboard Queries (`key` / `keyp`)
- `key(name) -> bool`
  Returns `true` while the named key is held down.
- `keyp(name) -> bool`
  Returns `true` only on the frame the named key was pressed.
- Supported `name` strings:
  - Any single ASCII character: `"a"`..`"z"`, `"0"`..`"9"`, `"/"`, `";"`, etc.
  - Navigation & modifiers: `"left"`, `"right"`, `"up"`, `"down"`, `"space"`,
    `"enter"` (`"return"`), `"tab"`, `"shift"`, `"ctrl"`, `"alt"`.
  *(Note: `Esc` is reserved by the runtime to open the pause/context menu.)*

### Touchscreen (`touch`)
- `touch() -> pressed, x, y, just_pressed`
  Maps the Cyberdeck's resistive touchscreen directly into your active virtual
  resolution (`160x100`, `128x128`, or `320x200`):
  - `pressed` (`bool`): `true` while stylus/finger touches the screen.
  - `x, y` (`number`): virtual pixel coordinates clamped to `0..sw()-1`,
    `0..sh()-1`.
  - `just_pressed` (`bool`): `true` only on the first frame of contact.

---

## 9. Math, Trigonometry & Bitwise

### Global PICO-8 Math (Angles in Turns `0.0 .. 1.0`)
- `flr(x)`, `ceil(x)`, `abs(x)`, `sqrt(x)`
- `sgn(x)` -> `-1` if `x < 0`, else `1`
- `min(a, b)`, `max(a, b)`
- `mid(a, b, c)` -> median/clamped value (e.g. `mid(0, x, 159)`)
- `rnd([max_or_tbl])`:
  - `rnd()` -> float in `[0, 1)`
  - `rnd(n)` -> float in `[0, n)`
  - `rnd(tbl)` -> random element from 1-based array `tbl`
- `srand(seed)` -> seeds deterministic PRNG
- `sin(turns)`, `cos(turns)`, `atan2(dx, dy) -> turns`:
  **Note:** Global `sin`/`cos`/`atan2` follow PICO-8 screen-space conventions:
  `1.0` full circle = `360 deg`, `0.25` = up (`sin(0.25) == -1`), so moving at
  angle `a` is simply `x += cos(a) * spd; y += sin(a) * spd`.
- Bitwise 32-bit integer ops:
  `band(a, b)`, `bor(a, b)`, `bxor(a, b)`, `bnot(a)`, `shl(a, n)`, `shr(a, n)`.

### Standard Lua `math.*` Module (Angles in Radians!)
For standard radian trigonometry, use the `math` table:
- `math.pi`, `math.huge`
- `math.sin(rad)`, `math.cos(rad)`, `math.tan(rad)`
- `math.asin(x)`, `math.acos(x)`, `math.atan2(y, x)` (`math.atan(y, x)`)
- `math.rad(deg)`, `math.deg(rad)`, `math.pow(a, b)`
- `math.floor(x)`, `math.ceil(x)`, `math.abs(x)`, `math.sqrt(x)`
- `math.min(a, b)`, `math.max(a, b)`
- `math.random()`, `math.random(hi)`, `math.random(lo, hi)`,
  `math.randomseed(s)`

---

## 10. Tables, Strings, Save Data & System

### Table Helpers
- `add(tbl, val, [index]) -> val` - appends (or inserts) into 1-based array.
- `del(tbl, val) -> removed_or_nil` - removes first matching element.
- `deli(tbl, [index]) -> removed_or_nil` - removes element at `index` (default
  last).
- `count(tbl, [val]) -> n` - length of array (or occurrences of `val`).
- `all(tbl)` - deletion-safe iterator: `for e in all(enemies) do ... end`.
- `foreach(tbl, fn)` - calls `fn(item)` over a snapshot of `tbl`.
- `pairs(tbl)`, `ipairs(tbl)`, `next(tbl, [k])`
- `table.insert(t, [pos], v)`, `table.remove(t, [pos])`,
  `table.concat(t, [sep], [i], [j])`
- Metatables: `setmetatable(t, mt)`, `getmetatable(t)`, `rawget(t, k)`,
  `rawset(t, k, v)`.

### String Helpers
- `sub(s, i, [j])` - character substring (`1`-based, negative indices from end;
  if `j` is explicitly `nil`, returns single character at `i`).
- `chr(b1, ...)` / `ord(s, [idx])` - ASCII code <-> character conversion.
- `split(s, [sep], [convert_nums]) -> tbl` - splits string (default `","` and
  auto-converts numbers).
- `tostr(v, [hex])` (`tostring`) / `tonum(v)` (`tonumber`) / `type(v)`
- `string.len`, `string.sub`, `string.char`, `string.byte`, `string.upper`,
  `string.lower`, `string.rep`, `string.find`, `string.format` (`%d`, `%x`,
  `%X`, `%04d`, `%f`, `%s`).

### Persistent Save Data (`cartdata`)
Saves 64 `f32` numbers (`256` bytes) to `/sdcard/user/.config/jelly/<id>.dat`
automatically when modified (flushed on pause, tab unfocus, or exit):
- `cartdata("my_game_id") -> ok` - opens/loads save slot file once in `_init()`.
- `dget(index) -> num` - reads slot `index` (`0..63`).
- `dset(index, val)` - writes `val` to slot `index` (`0..63`).

### System, Timing & Diagnostics
- `time()` (or `t()`) -> elapsed seconds since cartridge start (`float`).
- `stat(id) -> num`:
  - `stat(0)` - free total RAM (SRAM + PSRAM) in KB
  - `stat(1)` - CPU frame load ratio (`0.0 .. 1.0+` of 16.67ms 60 FPS budget)
  - `stat(7)` - actual measured FPS
  - `stat(8)` - target FPS (`60` or `30`)
  - `stat(32)` - touch X coordinate
  - `stat(33)` - touch Y coordinate
  - `stat(34)` - touch pressed (`1` or `0`)
- `printh(msg)` - prints `[jelly] <msg>` to USB serial debug log.
- `assert(cond, [msg])`, `error(msg)`, `pcall(fn, ...)`

---

## 11. Minimal `.jelly` Example

```lua
-- Save as /sdcard/user/demo.jelly or edit with: vim user/demo.jelly
local px, py = 80, 50
local bullets = {}

function _init()
    res(0) -- 160x100 widescreen @ 60 FPS
    cartdata("demo_save")
end

function _update60()
    if btn(0) then px -= 1.5 end
    if btn(1) then px += 1.5 end
    if btn(2) then py -= 1.5 end
    if btn(3) then py += 1.5 end
    px = mid(4, px, sw() - 5)
    py = mid(4, py, sh() - 5)

    local tp, tx, ty, tjust = touch()
    if tp then px, py = tx, ty end

    if btnp(4) or tjust then
        add(bullets, { x = px, y = py - 4, vy = -2.5 })
        tone(660, 45, 3, 5)
    end

    for b in all(bullets) do
        b.y += b.vy
        if b.y < -4 then del(bullets, b) end
    end
end

function _draw()
    cls(1)
    for b in all(bullets) do
        rectfill(b.x - 1, b.y - 2, b.x + 1, b.y + 2, 10)
    end
    circfill(px, py, 4, 11)
    print("fps:" .. stat(7), 2, 2, 7)
end
```
