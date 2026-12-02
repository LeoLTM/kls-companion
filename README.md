# Kelly KLS Controller Protocol & Companion

Desktop companion application for Kelly Controls KLS series motor controllers, written in Rust, and documentation of their serial / UART protocol.

Built with Rust, egui, serialport and serde.

This is an independent project. It is not affiliated with or endorsed by Kelly Controls; product names are used only to identify compatible hardware. Wrong settings can damage hardware or cause motor runaway. Use at your own risk.

---

## 1. Serial Protocol Overview

- **Port**: 19200 baud, 8N1, no flow control
- **Frame**: `[cmd, len, data[len], checksum]` with `len <= 16`; checksum is the sum of all previous bytes modulo 256. Replies repeat the command code.

| Command | Code | Data | Reply |
|---|---|---|---|
| Code version (handshake) | `0x11` | - | version bytes |
| Phase current AD | `0x35` | - | 5 x `u16` BE |
| User monitor 1 | `0x3A` | - | 16 bytes |
| User monitor 2 | `0x3B` | - | 16 bytes |
| Quit / enter / check identify | `0x42` / `0x43` / `0x44` | - | status |
| Flash open | `0xF1` | - | ack |
| Flash read | `0xF2` | `addr_lo, count, addr_hi` | `count` bytes (no address echo) |
| Flash write (buffered) | `0xF3` | `addr_lo, count, addr_hi, bytes…` (max. 13 bytes) | ack |
| Flash close (burn) | `0xF4` | - | ack |

`0x1B` samples the ADC and is **not** a parameter read, and `0x42` is **not** a parameter write. The app does not use `0x35` and `0x42`..`0x44`.

There is no single-parameter access. Configuration is one 512-byte image: reading is `F1` + 32 x `F2` (16 bytes each), writing is `F1` + 40 x `F3` (39 x 13 + 5 bytes) + `F4`.

### How this app writes

1. Refuse unless the model/firmware is supported and the motor reports 0 RPM.
2. Read the image until two consecutive reads agree; module name, user name, serial number and firmware must match the image that was edited.
3. Apply only the edited fields and transfer the image, retrying lost blocks. Any failure up to here aborts before `F4`.
4. Burn once (never repeated), then read back and compare all 512 bytes.

---

## 2. Telemetry

Offsets are within the 16-byte payload (frame bytes 2..17). All values are unscaled.

| Monitor 1 (`0x3A`) | Field | | Monitor 2 (`0x3B`) | Field |
|---|---|---|---|---|
| 0 | Throttle AD (0..255 = 0..5 V) | | 0..1 | Fault bits, `u16` BE |
| 1 | Brake AD | | 2..3 | Motor speed (RPM), `u16` BE |
| 2 | Brake switch 1 | | 4..5 | Phase current (A), `u16` BE |
| 3 | Foot switch | | | |
| 4 / 5 | Forward / reverse switch | | | |
| 6 / 7 / 8 | Hall A / B / C | | | |
| 9 | Battery voltage (V) | | | |
| 10 / 11 | Motor / controller temperature (°C) | | | |
| 12 / 13 | Set / actual direction (1 = reverse) | | | |
| 14 | Brake switch 2 | | | |
| 15 | Low speed | | | |

Fault bits: 0 identification, 1 over voltage, 2 low voltage, 4 motor locked, 5 internal supply, 6 controller over temperature, 7 high pedal, 9 reset, 10 pedal, 11 Hall sensor, 13 emergency reverse, 14 motor over temperature, 15 current meter.

---

## 3. Calibration Image

Decimal byte offsets into the 512-byte image; `20.7` is bit 7 of byte 20. Multi-byte values are big endian. The firmware version is the `u16` at offset 16 (`0109` = 0x0109). Supported: KLS/KBLS/KBSS modules with firmware 0x0104 or newer. Ranges are those for firmware 0x0109; older firmware uses tighter limits for some fields, and `low_volt`/`over_volt` depend on the voltage class in the module name where it can be derived (KLS names; KBLS/KBSS use the range listed below).

### Vehicle

| Offset | Key | Label | Type | Range | Unit | Since FW | Access |
|---|---|---|---|---|---|---|---|
| 0 | `module_name` | Module Name | Ascii(8) | - | - | 104 | read-only |
| 8 | `user_name` | User Name | Ascii(4) | - | - | 104 | read-only |
| 12 | `serial_number` | Serial Number | Hex(4) | - | - | 104 | read-only |
| 16 | `sw_version` | Software Version | Hex(4) | - | - | 104 | read-only |
| 23 | `ctrl_volt` | Controller Volt | U16 | 0..144 | V | 104 | read-only |
| 29 | `hall_galv` | Hall Galvanometer Rate | U16 | 0..1000 | A | 109 | read-only |
| 31 | `phase_curr_max_ad` | PhaseCurr Max AD | U16 | 409..2048 | AD | 109 | read-only |
| 82 | `brake_sw_level` | Brake_SW_Level | U8 | 0..255 | - | 109 | read-only |
| 498 | `j_can_address` | J CAN Address | U8 | 0..253 | - | 109 | R/W |
| 25 | `low_volt` | Low Volt | U16 | 18..180 | V | 104 | R/W ⚠ |
| 27 | `over_volt` | Over Volt | U16 | 18..180 | V | 104 | R/W ⚠ |
| 37 | `motor_current_pct` | Motor_Current% | U8 | 20..100 | % | 104 | R/W ⚠ |
| 38 | `battery_current_pct` | Battery_Current% | U8 | 20..100 | % | 104 | R/W ⚠ |
| 56 | `identify_angle` | Identify Angle | U8 | 85..170 | - | 104 | R/W ⚠ |
| 92 | `tps_low_err` | TPS Low Err | U8 | 0..20 | % | 104 | R/W |
| 93 | `tps_high_err` | TPS High Err | U8 | 80..100 | % | 104 | R/W |
| 95 | `tps_type` | TPS Type | U8 | 1..2 | - | 104 | R/W ⚠ |
| 96 | `tps_dead_low` | TPS Dead Low | U8 | 0..60 | % | 104 | R/W ⚠ |
| 97 | `tps_dead_high` | TPS Dead High | U8 | 40..100 | % | 104 | R/W ⚠ |
| 98 | `tps_fwd_map` | TPS Fwd MAP | U8 | 0..100 | % | 104 | R/W |
| 99 | `tps_rev_map` | TPS Rev MAP | U8 | 0..100 | % | 104 | R/W |
| 100 | `brake_type` | Brake Type | U8 | 0..2 | - | 106 | R/W |
| 101 | `brake_dead_low` | Brake Dead Low | U8 | 5..40 | % | 106 | R/W |
| 102 | `brake_dead_high` | Brake Dead High | U8 | 60..95 | % | 106 | R/W |
| 105 | `max_output_fre` | Max Output Fre | U16 | 50..1200 | Hz | 104 | R/W |
| 107 | `max_speed` | Max Speed | U16 | 0..16000 | RPM | 104 | R/W |
| 109 | `max_fwd_speed_pct` | Max Fwd Speed % | U8 | 0..100 | % | 104 | R/W |
| 110 | `max_rev_speed_pct` | Max Rev Speed % | U8 | 0..100 | % | 104 | R/W |
| 111 | `midspeed_forw` | MidSpeed Forw Speed % | U8 | 0..100 | % | 109 | R/W |
| 112 | `midspeed_rev` | MidSpeed Rev Speed % | U8 | 0..100 | % | 109 | R/W |
| 113 | `lowspeed_forw` | LowSpeed Forw Speed % | U8 | 0..100 | % | 109 | R/W |
| 114 | `lowspeed_rev` | LowSpeed Rev Speed % | U8 | 0..100 | % | 109 | R/W |
| 126 | `three_speed` | Three Speed | U8 | 0..2 | - | 109 | R/W |
| 127 | `pwm_frequency` | PWM Frequency | U8 | 5..20 | kHz | 105 | R/W ⚠ |
| 180 | `aircraft_remote` | Aircraft Remote | U8 | 0..1 | - | 109 | R/W ⚠ |
| 181 | `aircraft_cnt_err` | Aircraft Cnt Err | U8 | 0..255 | - | 109 | R/W |
| 182 | `aircraft_min_cnt` | Aircraft Min Cnt | U16 | 0..20000 | - | 109 | R/W |
| 184 | `aircraft_max_cnt` | Aircraft Max Cnt | U16 | 0..20000 | - | 109 | R/W |

### Motor

| Offset | Key | Label | Type | Range | Unit | Since FW | Access |
|---|---|---|---|---|---|---|---|
| 258 | `motor_nom_curr` | Motor Nominal Curr | U16 | 0..1000 | A | 109 | R/W ⚠ |
| 268 | `motor_poles` | Motor Poles | U8 | 2..128 | - | 104 | R/W ⚠ |
| 269 | `speed_sensor_type` | Speed Sensor Type | U8 | 2..4 | - | 104 | R/W ⚠ |
| 270 | `encoder_pulses` | Encoder Pulses | U16 | 0..65535 | - | 109 | R/W ⚠ |
| 272 | `resolver_poles` | Resolver Poles | U8 | 2..32 | - | 104 | R/W ⚠ |
| 310 | `min_excitation` | Min Excitation Current | U16 | 0..100 | A | 104 | R/W |
| 318 | `motor_temp_sensor` | Motor Temp Sensor | U8 | 0..2 | - | 104 | R/W |
| 319 | `high_temp_cut` | High Temp Cut | U8 | 60..170 | °C | 104 | R/W ⚠ |
| 320 | `high_temp_resume` | High Temp Resume | U8 | 60..170 | °C | 104 | R/W |
| 321 | `high_temp_start` | High Temp Str | U8 | 0..170 | °C | 106 | R/W |
| 322 | `high_temp_weak_pct` | High Temp Weak % | U8 | 0..100 | % | 106 | R/W |
| 332 | `line_hall_zero` | Line Hall Zero | U16 | 1..1023 | - | 105 | R/W |
| 334 | `line_hall_amp` | Line Hall Amplitude | U16 | 1..1023 | - | 105 | R/W |
| 336 | `line_hall_high_err` | Line Hall High Err | U16 | 1..1023 | - | 105 | R/W |
| 338 | `line_hall_low_err` | Line Hall Low Err | U16 | 1..1023 | - | 105 | R/W |
| 340 | `swap_motor_phase` | Swap Motor Phase | U8 | 0..255 | - | 104 | R/W (FW ≥ 109) ⚠ |
| 341 | `resolver_init_angle` | Resolver Init Angle | U16 | 0..65535 | - | 104 | R/W (FW ≥ 109) ⚠ |
| 343 | `hall_0deg` | 0° Hall value | U8 | 0..7 | - | 104 | R/W (FW ≥ 109) ⚠ |
| 344 | `hall_60deg` | 60° Hall value | U8 | 0..7 | - | 104 | R/W (FW ≥ 109) ⚠ |
| 345 | `hall_120deg` | 120° Hall value | U8 | 0..7 | - | 104 | R/W (FW ≥ 109) ⚠ |
| 346 | `hall_180deg` | 180° Hall value | U8 | 0..7 | - | 104 | R/W (FW ≥ 109) ⚠ |
| 347 | `hall_240deg` | 240° Hall value | U8 | 0..7 | - | 104 | R/W (FW ≥ 109) ⚠ |
| 348 | `hall_300deg` | 300° Hall value | U8 | 0..7 | - | 104 | R/W (FW ≥ 109) ⚠ |
| 349 | `fwd_ha_rising` | Forward HA Rising edge | U8 | 0..7 | - | 104 | R/W (FW ≥ 109) ⚠ |
| 350 | `fwd_ha_falling` | Forward HA Falling edge | U8 | 0..7 | - | 104 | R/W (FW ≥ 109) ⚠ |
| 351 | `rev_ha_rising` | Reverse HA Rising edge | U8 | 0..7 | - | 104 | R/W (FW ≥ 109) ⚠ |
| 352 | `rev_ha_falling` | Reverse HA Falling edge | U8 | 0..7 | - | 104 | R/W (FW ≥ 109) ⚠ |

### Control

| Offset | Key | Label | Type | Range | Unit | Since FW | Access |
|---|---|---|---|---|---|---|---|
| 128 | `iq_kp` | IQ Kp | U16 | 0..32767 | - | 105 | R/W |
| 130 | `iq_ki` | IQ Ki | U16 | 0..32767 | - | 105 | R/W |
| 134 | `id_kp` | ID Kp | U16 | 0..32767 | - | 105 | R/W |
| 136 | `id_ki` | ID Ki | U16 | 0..32767 | - | 105 | R/W |
| 138 | `id_err` | ID Err | U16 | 15000..32767 | - | 109 | R/W ⚠ |
| 200 | `hs_acqr_kp` | HS_ACQR_Kp | U16 | 0..32767 | - | 109 | R/W |
| 202 | `hs_acqr_ki` | HS_ACQR_Ki | U16 | 0..32767 | - | 109 | R/W |
| 204 | `hs_acdr_kp` | HS_ACDR_Kp | U16 | 0..32767 | - | 109 | R/W |
| 206 | `hs_acdr_ki` | HS_ACDR_Ki | U16 | 0..32767 | - | 109 | R/W |
| 226 | `brk_ad_brk_pct` | BRK_AD Brk % | U8 | 0..50 | % | 106 | R/W |
| 227 | `anti_theft_pct` | Anti-theft Current | U8 | 0..30 | % | 109 | R/W |
| 228 | `brk_speed_limit` | Brk_Speed Limit | U16 | 0..500 | RPM | 109 | R/W |
| 230 | `rls_tps_brk_pct` | RLS_TPS Brk % | U8 | 0..50 | % | 104 | R/W |
| 231 | `ntl_brk_pct` | NTL Brk % | U8 | 0..50 | % | 104 | R/W |
| 239 | `accel_time` | Accel Time | U8 | 1..250 | x0.1s | 104 | R/W |
| 240 | `accel_rls_time` | Accel Rls Time | U8 | 1..250 | x0.1s | 104 | R/W |
| 241 | `brake_time` | Brake Time | U8 | 1..250 | x0.1s | 104 | R/W |
| 242 | `brake_rls_time` | Brake Rls Time | U8 | 1..250 | x0.1s | 104 | R/W |
| 243 | `brk_sw_brk_pct` | BRK_SW Brk % | U8 | 0..50 | % | 104 | R/W |
| 244 | `change_dir_brk_pct` | Change Dir Brk % | U8 | 0..50 | % | 105 | R/W |
| 245 | `compensation` | Compensation % | U8 | 0..100 | % | 109 | R/W |
| 246 | `ivt_brk_max` | IVT BRK Max | U16 | 0..10000 | RPM | 109 | R/W |
| 248 | `ivt_brk_min` | IVT BRK Min | U16 | 0..5000 | RPM | 109 | R/W |
| 250 | `torque_speed_kp` | Torque Speed Kp | U16 | 0..10000 | - | 104 | R/W |
| 252 | `torque_speed_ki` | Torque Speed Ki | U16 | 0..500 | - | 104 | R/W |
| 254 | `speed_err_limit` | Speed Err Limit | U16 | 50..4000 | - | 104 | R/W |

### Features

| Offset | Key | Label | Type | Range | Unit | Since FW | Access |
|---|---|---|---|---|---|---|---|
| 20.0 | `startup_h_pedal` | Startup H-Pedal | bit | 0..1 | - | 104 | R/W ⚠ |
| 20.1 | `brake_h_pedal` | Brake H-Pedal | bit | 0..1 | - | 104 | R/W |
| 20.2 | `ntl_h_pedal` | NTL H-Pedal | bit | 0..1 | - | 104 | R/W |
| 20.4 | `joystick` | Joystick | bit | 0..1 | - | 105 | R/W ⚠ |
| 20.5 | `exchange_ab` | Exchange AB | bit | 0..1 | - | 109 | R/W ⚠ |
| 20.6 | `three_gears_switch` | Three Gears Switch | bit | 0..1 | - | 104 | R/W |
| 20.7 | `boost` | Boost | bit | 0..1 | - | 104 | R/W |
| 21.0 | `foot_switch` | Foot Switch | bit | 0..1 | - | 104 | R/W ⚠ |
| 21.1 | `sw_level` | SW Level | bit | 0..1 | - | 104 | read-only |
| 21.3 | `controller_type_kim` | Controller Type KIM | bit | 0..1 | - | 104 | read-only |
| 21.4 | `cruise` | Cruise | bit | 0..1 | - | 105 | R/W |
| 21.5 | `anti_theft_en` | Anti-theft | bit | 0..1 | - | 109 | R/W |
| 21.6 | `anti_slip` | Anti-Slip | bit | 0..1 | - | 109 | R/W |
| 21.7 | `change_direction` | Change Direction | bit | 0..1 | - | 104 | R/W ⚠ |

---

## 4. GUI Companion Application & Visualizers

The `kls-companion` desktop application, built with `eframe`/`egui`, shows live telemetry and edits the controller configuration. It has five tabs: Dashboard, Live Chart, Parameters (OEM), Setup Helpers and Serial Logs. Settings such as the mode and wheel size are kept between sessions.

### Key Features
- **Telemetry Dashboard**: Battery voltage, phase current, motor RPM, road speed (once a wheel size is set), controller and motor temperature, throttle and brake voltage, set/actual direction, switch and Hall states, and decoded faults. Polled about every 100 ms.
- **Live Chart**: Battery voltage, phase current and RPM over the last 60 seconds, drawn with `egui_plot`.
- **Parameter Catalog (105 Parameters)**: The fields listed in section 3 across four sub-tabs. Only fields known to the connected firmware are shown; read-only fields are marked 🔒.
  - **🚗 Vehicle**: Controller identity, voltage cut-offs (`Low Volt`, `Over Volt`), current limits (`Motor_Current%`, `Battery_Current%`), throttle and brake deadzones, throttle MAP, speed limits and speed modes, RC remote input.
  - **⚡ Motor**: Motor poles, speed sensor type (Hall, resolver or line Hall), temperature protection (`High Temp Cut`, `High Temp Resume`, `High Temp Str`), line Hall calibration and Hall angle sequences from auto-identification.
  - **🎛 Control**: FOC current loop gains (`IQ Kp/Ki`, `ID Kp/Ki`), high-speed gains (`HS_ACQR_Kp/Ki`, `HS_ACDR_Kp/Ki`), acceleration/braking ramp times, regen strength percentages, and torque-mode speed loop limits.
  - **☑ Features**: The 14 feature bits. `SW Level` and `Controller Type KIM` are read-only.
- **Simple and Advanced Mode**: Simple mode (the default) shows only the everyday settings: identity, voltage and current limits, pedals, speed limits, temperature protection, ramps, regen and common features. Advanced mode shows every parameter, including motor and sensor setup, Hall tables and control loop gains. Staged changes to hidden parameters are announced and always listed in the write dialog.
- **Real Units**: Next to the raw value, parameters show what it means: ramp times in seconds, pedal percentages in volts, speed percentages in RPM, RPM limits as road speed, `Max Output Fre` as the RPM it allows, and `Motor Poles` as pole pairs. The write dialog shows the same for each change.
- **Hover Tooltips**: Hovering over a parameter's offset, label, numeric value, checkbox or read-only value shows a description; numeric fields also show the allowed range.
- **Visualizer Panel**: Illustrative plots beside the parameter table, drawn from the staged values. They are simplified models, not measurements from the controller.
  - **Throttle & Brake Response Curves** (Vehicle, Features): Forward and reverse throttle curves from deadzones and MAP midpoint; linear brake regen curve scaled by `BRK_AD Brk %`.
  - **PI Step Response Simulation** (Control): Simulated step response of the IQ and ID current loops for the set `Kp`/`Ki`.
  - **Low/High Speed Gain Transition** (Control): `Kp` of the Q and D axis over RPM, switching from the `IQ`/`ID` to the `HS_ACQR`/`HS_ACDR` gains at 400 RPM.
  - **Ramp Dynamics** (Control): Torque build-up and release for driving and braking.
  - **Thermal Foldback Curve** (Motor): Allowed current between `High Temp Str` and `High Temp Cut`, with the resume threshold.
  - **Hall Commutation Diagram** (Motor): Hall sensor sequence values at 0°, 60°, 120°, 180°, 240° and 300° electrical angle.
- **Setup Helpers**:
  - **Vehicle Speed**: Wheel diameter (mm or inches), gear ratio and km/h or mph. Converts RPM to road speed, and stages `Max Speed` from a target top speed, warning if `Max Output Fre` would prevent reaching it.
  - **Throttle and Brake Calibration**: Measures the pedal released and fully pressed (1.5 s each, keeping the worst-case reading), suggests `Dead Low`/`Dead High` with a 5 % margin within the firmware's limits, warns if the throttle would trip `TPS Low/High Err`, and stages the values for review. Measuring the pressed throttle requires confirming that the drive wheel is off the ground.
- **Staged, Verified Writes**: Edits are collected and reviewed in one dialog, range-checked against the connected firmware, written as one image and verified by read-back. Writing is locked while the motor turns.
- **Power-Cycle Reminder**: After a successful write a banner says the settings are not active yet. It only goes away once the user confirms in a dialog that the controller was power-cycled, and it is kept if the app is closed first.
- **JSON Profile Export & Import**: Profiles contain all numeric values known to the connected firmware plus the raw image, both including staged edits. Importing only stages the values that pass validation, lists the skipped ones, and does not use the raw image. Profiles from versions that used the old addressing are rejected.
- **Serial Logs**: The most recent 500 log lines, including sent and received frames in hex.

---

## 5. Hardware Smoke Test

Read-only check against a connected controller:

```sh
KLS_PORT=/dev/ttyUSB0 cargo test hardware_read -- --ignored --nocapture
```
