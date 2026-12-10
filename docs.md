# P4 Cyberdeck — Technical Project Documentation

A portable DIY cyberdeck in a horizontal candybar form factor (BlackBerry Passport style) built around the dual-core RISC-V **Waveshare ESP32-P4-Pico** microcontroller and **Rust** firmware (`std` + `ESP-IDF v5.4`).

---

## 1. Bill of Materials (BOM)

| Subsystem | Component | Key Specs / Dimensions |
| :--- | :--- | :--- |
| **Main MCU** | Waveshare ESP32-P4-Pico | RISC-V 400 MHz, USB OTG High-Speed, ES8311 codec + NS4150B amplifier |
| **Display** | 4.0" SPI TFT (ILI9488) | 480×320 px, RGB666 mode, red PCB + `XPT2046` resistive touch |
| **Keyboard** | M5 donor (`XW-M8-W306A-V1.1`) | Dome-switch PCB + silicone membrane, 2.4 GHz wireless |
| **Keyboard Receiver** | USB dongle `HTX-697D V1.0` | Bare-PCB USB HID receiver (Air Mouse packets filtered in software) |
| **Radio Coprocessor** | ESP32-WROOM DevKit | Classic ESP32 (`48×25×8 mm`), Wi-Fi + Bluetooth/BLE coprocessor |
| **Battery** | Li-Po `606090` | 3.7 V, `95 × 65 × 6.7 mm` |
| **Charger** | `HW-373` module (`TP4056`) | USB Type-C with DW01A protection |
| **5V Boost** | 5V Step-Up (e.g. MT3608) | `+5V` rail for P4, WROOM, USB dongle, and expansion port |
| **Audio** | 23 mm speaker + 3.5 mm jack | `PJ-320A` (5-pin switched) + RC filter or `GY-PCM5102` I2S DAC |
| **Battery Monitor** | 1:2 voltage divider | `2 × 100 kΩ` resistors + `100 nF` ceramic capacitor |
| **Switch & Expansion** | Slide switch + `1×7` header | 3-pin power toggle; right-angle 2.54 mm header in rear Game Boy bay |

---

## 2. Complete Pinout Map (ESP32-P4-Pico)

All interfaces are routed with zero conflicts across SPI, USB, ADC, and the expansion bay.

### 2.1. 4.0" ILI9488 Display (`SPI2_HOST`)
| Display Pin | ESP32-P4-Pico Pin | Header Side | Notes |
| :--- | :--- | :--- | :--- |
| `VCC` | `3V3` or `5V` | Right row | Depending on `J1` regulator jumper on the display |
| `GND` | `GND` | Right row | Common ground |
| `SCK` | `GPIO 20` | Right row | SPI2 Clock |
| `SDI (MOSI)` | `GPIO 21` | Right row | SPI2 MOSI (**do not connect** `SDO/MISO`) |
| `DC (RS)` | `GPIO 22` | Right row | Data / Command select |
| `CS` | `GPIO 23` | Right row | Chip Select |
| `RESET` | `GPIO 26` | Right row | Hardware display reset |
| `LED` | `GPIO 27` (via `100 Ω` resistor) | Right row | Display backlight (`LEDC` PWM, `10–100%`, `20%` idle dim) |
| `SDO` | **DO NOT CONNECT** | — | Display MISO output (leave unconnected before `TCK`!) |

### 2.2. Resistive Touchscreen (`XPT2046`, separate SPI bus)
| Display Pin | ESP32-P4-Pico Pin | Header Side | Notes |
| :--- | :--- | :--- | :--- |
| `TCK` | `GPIO 33` | Right row | Touchscreen SPI Clock (`T_CLK`) |
| `TCS` | `GPIO 46` | Right row | Touchscreen Chip Select (`T_CS`) |
| `TDI` | `GPIO 24` | Left row (bottom) | Touch Data In / `MOSI` (P4 → `XPT2046`) |
| `TDO` | `GPIO 25` | Left row (bottom) | Touch Data Out / `MISO` (`XPT2046` → P4) |
| `PEN` | `GPIO 2` | Left row | `PENIRQ` — touch interrupt (active `LOW`) |

### 2.3. Keyboard Receiver `HTX-697D V1.0` (`USB OTG`)
*Dongle orientation: meander PCB antenna at top, 4 long pads at bottom, numbered left to right.*

| Dongle Pad | `USB` Connector (4-pin MX1.25 on P4) | Notes |
| :--- | :--- | :--- |
| `1` (left, long) | `V` (`+5V VBUS`) | Always verify cable polarity with a multimeter! |
| `2` (shorter) | `D-` | USB Data- |
| `3` (shorter) | `D+` | USB Data+ |
| `4` (right, long) | `G` (`GND`) | Connected to ground pour and vias |

### 2.4. `ESP32-WROOM` Radio Modem (two supported modes)

#### Mode A (Recommended for native sockets & SSH): `esp-hosted-mcu` over `SPI3`
| Signal | ESP32-P4-Pico Pin | ESP32-WROOM Pin | Purpose |
| :--- | :--- | :--- | :--- |
| `SPI CLK` | `GPIO 14` | `GPIO 18` | SPI3 Clock |
| `SPI MOSI` | `GPIO 15` | `GPIO 23` | Data P4 → WROOM |
| `SPI MISO` | `GPIO 6` | `GPIO 19` | Data WROOM → P4 |
| `SPI CS` | `GPIO 17` | `GPIO 5` | Chip Select |
| `HANDSHAKE` | `GPIO 18` | `GPIO 2` | DMA buffer ready |
| `DATA_READY` | `GPIO 19` | `GPIO 4` | Packet receive interrupt |
| `RESET_SLAVE` | `GPIO 54` | `EN` (`RST`) | Hardware modem reset |

#### Mode B (Simplified AT/RPC bridge in Arduino IDE): `UART1`
| Signal | ESP32-P4-Pico Pin | ESP32-WROOM Pin | Purpose |
| :--- | :--- | :--- | :--- |
| `UART TX -> RX` | `GPIO 14` (TX1) | `GPIO 16` (RX2) | Commands from P4 to WROOM (`115200 8N1`) |
| `UART RX <- TX` | `GPIO 15` (RX1) | `GPIO 17` (TX2) | Responses from WROOM to P4 (`\x04` terminator) |

### 2.5. Battery Charge Monitoring (`ADC1`)
* `Switched VBAT` (after power switch) → `100 kΩ` resistor → **`GPIO 16`**
* **`GPIO 16`** → `100 kΩ` resistor + `100 nF` capacitor in parallel → **`GND`**
* Battery voltage formula:
  $$V_{\text{bat}} = 2 \cdot V_{\text{GPIO16}}$$
  *(ADC input range: $1.50\text{ V} \dots 2.10\text{ V}$ for $V_{\text{bat}} \in [3.0\text{ V}, 4.2\text{ V}]$, attenuation `ADC_ATTEN_DB_12`).*

### 2.6. Audio Path: 23 mm Speaker + 3.5 mm Jack
> **CRITICAL:** The onboard `NS4150B` amplifier is a bridge-tied load (BTL) Class-D stage. Never short `SPK-` to system `GND`!

* **Wiring via switched jack (`PJ-320A`):**
  * `SPK -` on P4 → directly and **only** to `-` of the 23 mm speaker.
  * `SPK +` on P4 → to the jack input contact:
    * Through the normally-closed jack switch → to `+` of the 23 mm speaker (mechanically disconnects when headphones are plugged in).
    * Through a series `100–220 µF` capacitor (`+` toward `SPK+`) and `68–100 Ω` resistor → to tied `Tip + Ring` (L+R) of the headphones, plus a `22 nF` ceramic cap to `GND` for PWM filtering.
  * Headphone `Sleeve` → to system **`GND`** on P4.
* **Alternative (stereo Hi-Fi DAC `GY-PCM5102`):**
  * `BCK = GPIO 4`, `LCK = GPIO 5`, `DIN = GPIO 3`, `SCK = GND`, `VIN = 5V`, `GND = GND`.

### 2.7. Rear Modular Bay (Game Boy Style, `1×7` Header)
| Connector Pin | Line | ESP32-P4-Pico Pin | Description |
| :--- | :--- | :--- | :--- |
| **1** | `GND` | `GND` | Common ground |
| **2** | `KEY` | *(removed pin)* | Mechanical reverse-polarity key |
| **3** | `3V3` | `3V3` | 3.3 V logic power |
| **4** | `5V` | `+5V` rail | High-current module power |
| **5** | `SDA / TX` | `GPIO 47` | I2C Data or UART TX |
| **6** | `SCL / RX` | `GPIO 48` | I2C Clock or UART RX |
| **7** | `IO` | `GPIO 32` | Free digital GPIO / PWM / Interrupt |

### 2.8. Rear Tactile Buttons (`L4` & `R4`)
* Wired without external resistors (active `LOW` to `GND`; firmware enables `GPIO_PULLUP_ONLY` + `15 ms` debounce):
  * **`L4`** → **`GPIO 3`** (left row of `ESP32-P4-Pico` header, right below `GPIO 2`) and **`GND`**.
  * **`R4`** → **`GPIO 4`** (left row of `ESP32-P4-Pico` header, below `GPIO 3`) and **`GND`**.
  * Spare adjacent free pin in the same row: **`GPIO 5`**. (Do not use `GPIO 0` or `GPIO 1` — connected to the `32.768 kHz` crystal).
* Configuration in `/sdcard/user/config.ini` (applied live via `reload` or Web Studio):
  * `l4_pin = 3`, `r4_pin = 4`
  * `l4 = a`, `r4 = Enter` (supports letters, digits, `Enter`, `Space`, `Esc`, `Tab`, `Backspace`, `Del`, `Up/Down/Left/Right`, `F1..F12`, combos like `Ctrl+C`, `Alt+X`, `none`).

### 2.9. RP2040 Lab Module (Oscilloscope + Multimeter) in Rear Bay
The `RP2040` cartridge (`rp2040_lab/` firmware) plugs into the `1×7` header (Section 2.7). Host driver `src/modbay.rs` communicates over `UART2`, `921600 8N1`.

| Connector Pin | P4 | RP2040 | Purpose |
| :--- | :--- | :--- | :--- |
| **1** `GND` | `GND` | `GND` | Common ground |
| **3** `3V3` | `3V3` | `3V3` | Module power |
| **5** `TX` | `GPIO 47` | `GP1` (UART0 RX) | Commands P4 → module |
| **6** `RX` | `GPIO 48` | `GP0` (UART0 TX) | Replies module → P4 |
| **7** `IO` | `GPIO 32` (pull-up) | `GP2` (held `LOW`) | Presence detection |

* **RP2040 Measurement Pins** (`0…3.3 V` only — do not apply higher voltage without an external divider):
  * `GP26` (`ADC0`) — oscilloscope probe (up to `500 kSPS`, probe multiplier `probe_scale` in `/sdcard/user/.config/scope.ini`).
  * `GP27` (`ADC1`) — voltmeter (`dmm_v_scale` for external divider).
  * `GP28` (`ADC2`) — component test node: part under test (resistor, diode anode, continuity) between `GP28` and `GND`; reference resistors `1 kΩ` (`GP10`), `10 kΩ` (`GP11`), `100 kΩ` (`GP12`) from each GPIO to `GP28`.
* **Auto-Install:** When plugged in, P4 queries `ID`, copies the embedded `scope.elf` into `/sdcard/apps/` (with a `scope.mod` marker and CRC32 check), copies `scope.ico` into `/sdcard/user/icons/`, and adds the `scope` alias. When unplugged, the Desktop icon is greyed out and Terminal launch is blocked.
* **Build:** Run `./tools/build_apps.sh`, then `./tools/build_rp2040.sh` (the RP2040 firmware embeds `sdcard/apps/scope.elf`). Do not assign `GPIO 32/47/48` to rear buttons `L4`/`R4` while the module is in use.

---

## 3. Power Architecture

1. **Charging & Protection:** The `606090` Li-Po cell is wired to `B+` / `B-` of the `HW-373 (TP4056)` board.
2. **Main Power Switch:** `OUT-` goes to system `GND`. `OUT+` is switched by a 3-pin slide switch, forming the **`Switched VBAT` (`3.7–4.2 V`)** rail.
3. **`Switched VBAT` Loads:**
   * Keyboard PCB `XW-M8-W306A-V1.1` (`BAT+` and `BAT-` pads) — runs directly without its own small cell; side micro-switch set to `2.4G`.
   * Battery voltage monitoring divider (`GPIO 16`).
   * `IN+` input of the **5V Boost** converter.
4. **`+5V` Rail (Boost Output):**
   * Through a Schottky diode (`1N5819`) to **`VSYS`** on `ESP32-P4-Pico` (protects when flashing P4 via USB).
   * To `VIN (5V)` on `ESP32-WROOM` (recommended `100–220 µF` electrolytic decoupling cap near the board).
   * To `V` on the `HTX-697D` USB dongle and pin `4` of the modular bay.
5. **Bench Debugging Safety Rule:** Never tie the `5V` rails between `ESP32-P4-Pico` and `ESP32-WROOM` when both boards are plugged into a PC via USB at the same time.

---

## 4. Enclosure Mechanical Specs (CAD / FDM 180×180 mm)

The enclosure consists of 4 3D-printed parts: `faceplate.stl`, `midframe.stl`, `backplate.stl`, and `mod_bay_cover.stl`.

* **Outer dimensions:** `154.0 × 126.0 × 25.5 mm` (wall thickness `wall_t = 2.4 mm`).
* **Keyboard cutouts in `Faceplate` (4 horizontal slots top-to-bottom, centered at `X = 0`):**
  * Measured key-row widths: `[130.0, 133.0, 133.0, 130.0] mm`.
  * Actual cutouts with `+1.6 mm` clearance (`0.8 mm` per side): **`[131.6, 134.6, 134.6, 131.6] × 10.2 mm`**.
  * Row pitch along `Y`: **`11.6 mm`** (`1.4 mm` web).
  * Corner fillets: `R = 3.0 mm` on outer corners of rows 1 & 4, `R = 1.5 mm` on inner corners.
  * Internal pocket for silicone membrane skirt: at least **`140.0 × 47.0 × 1.0 mm`**.
* **Rear Expansion Bay (Game Boy Color style):**
  * Internal cartridge pocket: **`50.0 × 36.0 × 8.5 mm`** with snap-fit cover and opening for the `1×7` right-angle header.
* **3.5 mm Audio Jack Mount (top `+Y` or right `+X` edge):**
  * Through-hole **`Ø6.2 mm`** with outer flat counterbore **`Ø10.5 mm` (`0.8 mm` deep)**.
  * Internal cavity `14.5 × 7.0 × 5.5 mm` (+ `8 mm` for RC components and wiring) or `32.5 × 17.5 × 6.5 mm` pad for `GY-PCM5102`.

---

## 5. Software Architecture & Build Commands

### Project Structure (`~/Projects/cyberdeck`)
* **Toolchain:** Rust `nightly`, target `riscv32imafc-esp-espidf`, managed by `ESP-IDF v5.4` in `.embuild/espressif`.
* **`src/main.rs`:**
  * Custom SPI driver `Ili9488` implementing `DrawTarget<Color = Rgb666>` (`embedded-graphics`).
  * Terminal emulator with line wrapping, status bar, and cursor.
  * FFI polling of the USB keyboard queue and radio coprocessor interaction.
* **`components/usb_kbd/`:**
  * Native C component over `usb/usb_host.h` (`WHOLE_ARCHIVE` in `CMakeLists.txt`).
  * Automatically opens dongle HID interfaces (`bInterfaceClass == 0x03`), filters out `Air Mouse` gyro packets (`bInterfaceProtocol == 2`), and converts scan codes into `usb_kbd_event_t` events.

### Common Build Commands

1. **Standard build & flash for `ESP32-P4-Pico`:**
   ```bash
   cargo run --release
   ```

2. **Force rebuild after editing C components (`components/*`) or `sdkconfig.defaults`:**
   ```bash
   cargo clean --release -p esp-idf-sys -p p4-cyberdeck
   cargo build --release
   ```

3. **Flash `ESP32-WROOM` coprocessor with `esp-hosted-mcu` (one-time setup in `examples/wifi/sta/cp`):**
   ```bash
   export IDF_TOOLS_PATH=/Users/famiclone/Projects/cyberdeck/.embuild/espressif
   /Users/famiclone/Projects/cyberdeck/.embuild/espressif/esp-idf/v5.4/install.sh esp32
   source /Users/famiclone/Projects/cyberdeck/.embuild/espressif/esp-idf/v5.4/export.sh
   idf.py set-target esp32
   idf.py menuconfig   # SPI Full-Duplex + Bluetooth Controller Only (VHCI)
   idf.py build flash monitor
   ```

---

## 6. Hardware & Software Readiness Checklist

- [x] Rust + ESP-IDF v5.4 toolchain for `esp32p4`
- [x] Graphics & text rendering on 4.0" ILI9488 (`RGB666`)
- [x] USB Host HID `usb_kbd` driver & wireless input from `XW-M8` keyboard
- [x] Exact measurements of the 4 keyboard rows & 3D enclosure CAD specs
- [x] Wiring & software driver for `XPT2046` resistive touchscreen
- [x] `ESP32-WROOM` switched to `esp-hosted` (SPI) for full TCP/IP, SSH, and BLE
- [ ] Add battery monitoring (`GPIO 16`) to terminal header
- [ ] Mount 3.5 mm audio jack, `TP4056`, and `5V Boost` into final enclosure
