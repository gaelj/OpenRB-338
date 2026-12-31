//! APC40 mkII as a controller for the standalone app.
//!
//! The controller owns both MIDI ports of an APC40 mkII, puts it in Alternate Ableton Live
//! mode (all buttons momentary, all LEDs host-controlled), translates its controls to the
//! same [`Action`]s the Standard Mapping produces, and writes LEDs from OpenRB's actual state.
//! The ordinary MIDI input excludes the APC ports while this controller is on.

use std::time::{Duration, Instant};

use orb_engine::song::Device;
use orb_player::Snapshot;
use orb_player::midi::{Action, SynthButton, control_change};
use orb_player::midi_in::{self, Backend as InBackend, Device as InDevice, MidiIn, Packet, Wake};
use orb_player::midi_out::{Backend as OutBackend, Connection as OutConnection};

use crate::app::App;
use crate::model::{BAR, MAX_POS, Panel};

/// How often the controller looks for its APC40 mkII.
pub const SCAN: Duration = Duration::from_millis(500);
/// How often the LEDs are compared with the app state while connected.
const LED_REFRESH: Duration = Duration::from_millis(100);
/// Ignore the controller's initial fader/knob dump after the mode change.
const CONNECT_SETTLE: Duration = Duration::from_millis(750);

/// APC40 mkII pad palette entries used by the controller.
const PAD_OFF: u8 = 0;
const PAD_RED: u8 = 5;
const PAD_YELLOW: u8 = 13;
const PAD_GREEN: u8 = 21;
const PAD_CYAN: u8 = 37;
const PAD_BLUE: u8 = 45;

/// Puts the APC40 mkII in Alternate Ableton Live mode (all buttons momentary, all LEDs ours).
pub const MODE_SYSEX: [u8; 12] = [
    0xF0, 0x47, 0x7F, 0x29, 0x60, 0x00, 0x04, 0x42, 0x01, 0x00, 0x00, 0xF7,
];

/// The two pages of the controller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Mixer,
    Drums,
    User,
}

/// The selected drum machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Drum {
    #[default]
    Tr808,
    Tr909,
}

impl Drum {
    fn device(self) -> Device {
        match self {
            Drum::Tr808 => Device::Tr808,
            Drum::Tr909 => Device::Tr909,
        }
    }

    fn panel_row(self) -> usize {
        match self {
            Drum::Tr808 => 2,
            Drum::Tr909 => 3,
        }
    }
}

/// A continuous or two-position parameter selected by a device knob.
#[derive(Clone, Copy)]
struct Param {
    /// The device controller number (`Command::DeviceParam`).
    ctrl: u8,
    /// The panel control whose value the ring shows.
    panel: &'static str,
    /// A switch parameter takes 0 or 1, not 0..127.
    switch: bool,
}

const fn p(ctrl: u8, panel: &'static str, switch: bool) -> Param {
    Param {
        ctrl,
        panel,
        switch,
    }
}

const P303: &[Param] = &[
    p(8, "tb303_1.wave", true),
    p(2, "tb303_1.tune", false),
    p(3, "tb303_1.cutoff", false),
    p(4, "tb303_1.reso", false),
    p(5, "tb303_1.envmod", false),
    p(6, "tb303_1.decay", false),
    p(7, "tb303_1.accent", false),
];

const P808: &[&[Param]] = &[
    &[p(2, "tr808.ac_level", false)],
    &[
        p(3, "tr808.bd_level", false),
        p(4, "tr808.bd_tone", false),
        p(5, "tr808.bd_decay", false),
    ],
    &[
        p(6, "tr808.sd_level", false),
        p(7, "tr808.sd_tone", false),
        p(8, "tr808.sd_snappy", false),
    ],
    &[
        p(9, "tr808.lt_level", false),
        p(10, "tr808.lt_tuning", false),
        p(11, "tr808.slot3_switch", true),
    ],
    &[
        p(12, "tr808.mt_level", false),
        p(13, "tr808.mt_tuning", false),
        p(14, "tr808.slot4_switch", true),
    ],
    &[
        p(15, "tr808.ht_level", false),
        p(16, "tr808.ht_tuning", false),
        p(17, "tr808.slot5_switch", true),
    ],
    &[
        p(18, "tr808.rs_level", false),
        p(19, "tr808.slot6_switch", true),
    ],
    &[
        p(20, "tr808.cp_level", false),
        p(21, "tr808.slot7_switch", true),
    ],
    &[p(22, "tr808.cb_level", false)],
    &[
        p(23, "tr808.cy_level", false),
        p(24, "tr808.cy_tone", false),
        p(25, "tr808.cy_decay", false),
    ],
    &[
        p(26, "tr808.oh_level", false),
        p(27, "tr808.oh_decay", false),
    ],
    &[p(28, "tr808.ch_level", false)],
];

const P909: &[&[Param]] = &[
    &[p(2, "tr909.ac_level", false)],
    &[
        p(3, "tr909.bd_level", false),
        p(4, "tr909.bd_tune", false),
        p(5, "tr909.bd_attack", false),
        p(6, "tr909.bd_decay", false),
    ],
    &[
        p(7, "tr909.sd_level", false),
        p(8, "tr909.sd_tune", false),
        p(9, "tr909.sd_tone", false),
        p(10, "tr909.sd_snappy", false),
    ],
    &[
        p(11, "tr909.lt_level", false),
        p(12, "tr909.lt_tune", false),
        p(13, "tr909.lt_decay", false),
    ],
    &[
        p(14, "tr909.mt_level", false),
        p(15, "tr909.mt_tune", false),
        p(16, "tr909.mt_decay", false),
    ],
    &[
        p(17, "tr909.ht_level", false),
        p(18, "tr909.ht_tune", false),
        p(19, "tr909.ht_decay", false),
    ],
    &[p(20, "tr909.rs_level", false)],
    &[p(21, "tr909.cp_level", false)],
    &[
        p(22, "tr909.hh_level", false),
        p(23, "tr909.ch_decay", false),
    ],
    &[
        p(22, "tr909.hh_level", false),
        p(24, "tr909.oh_decay", false),
    ],
    &[
        p(25, "tr909.cc_level", false),
        p(26, "tr909.cc_tune", false),
    ],
    &[
        p(27, "tr909.rc_level", false),
        p(28, "tr909.rc_tune", false),
    ],
];

fn params_for(device: Device, instrument: usize) -> &'static [Param] {
    match device {
        Device::Tb303_1 | Device::Tb303_2 => P303,
        Device::Tr808 => P808.get(instrument % 12).copied().unwrap_or(&[]),
        Device::Tr909 => P909.get(instrument % 12).copied().unwrap_or(&[]),
        _ => &[],
    }
}

fn section_device(section: usize) -> Device {
    match section % 4 {
        0 => Device::Tb303_1,
        1 => Device::Tb303_2,
        2 => Device::Tr808,
        _ => Device::Tr909,
    }
}

/// The control translation and the LED layout. It has no MIDI ports, so tests drive it directly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Controller {
    page: Page,
    drum: Drum,
    /// BPM last set by the tempo knob or Tap Tempo, until the snapshot catches up.
    tempo_target: Option<u32>,
    /// The previous Tap Tempo press.
    last_tap: Option<Instant>,
}

impl Default for Controller {
    fn default() -> Self {
        Controller {
            page: Page::Mixer,
            drum: Drum::Tr808,
            tempo_target: None,
            last_tap: None,
        }
    }
}

impl Controller {
    pub fn page(&self) -> Page {
        self.page
    }

    pub fn drum(&self) -> Drum {
        self.drum
    }

    /// The section whose patterns the bottom pad row and scene buttons select: on Mixer the
    /// focused section, on Drums the selected drum machine.
    fn pattern_target(&self, panel: &Panel) -> (Device, usize) {
        match self.page {
            Page::Drums => (self.drum.device(), self.drum.panel_row()),
            Page::User => {
                let row = panel.focus.min(1);
                (section_device(row), row)
            }
            Page::Mixer => {
                let row = panel.focus & 3;
                (section_device(row), row)
            }
        }
    }

    /// One incoming MIDI message, as the actions it makes.
    pub fn handle(&mut self, msg: &[u8], panel: &Panel, snapshot: &Snapshot) -> Vec<Action> {
        self.handle_at(msg, panel, snapshot, Instant::now())
    }

    /// The same with the message's arrival time, for Tap Tempo.
    pub fn handle_at(
        &mut self,
        msg: &[u8],
        panel: &Panel,
        snapshot: &Snapshot,
        at: Instant,
    ) -> Vec<Action> {
        if msg.len() < 3 {
            return Vec::new();
        }
        let status = msg[0];
        let channel = status & 0x0F;
        let d1 = msg[1];
        let d2 = msg[2];
        match status & 0xF0 {
            0x90 if d2 > 0 => self.note(channel, d1, panel, snapshot, at),
            0xB0 => self.cc(channel, d1, d2, panel, snapshot),
            _ => Vec::new(),
        }
    }

    fn note(
        &mut self,
        ch: u8,
        note: u8,
        panel: &Panel,
        snapshot: &Snapshot,
        at: Instant,
    ) -> Vec<Action> {
        match note {
            0..=39 if ch == 0 => self.pad(note, panel),
            48..=52 | 66 if ch < 8 => self.track_button(ch, note, panel, snapshot),
            58 if ch == 0 && self.page == Page::User => synth_tap(panel, SynthButton::Down),
            59 if ch == 0 && self.page == Page::User => synth_tap(panel, SynthButton::Up),
            58 if ch == 0 => {
                self.drum = Drum::Tr808;
                vec![Action::Focus(2)]
            }
            59 if ch == 0 => {
                self.drum = Drum::Tr909;
                vec![Action::Focus(3)]
            }
            81 | 92 if ch == 0 => stop_actions(panel),
            82..=85 if ch == 0 => {
                let (_, row) = self.pattern_target(panel);
                vec![Action::Bank {
                    row: row as u8,
                    bank: note - 82,
                }]
            }
            87 if ch == 0 => {
                self.page = Page::Mixer;
                Vec::new()
            }
            88 if ch == 0 => {
                self.page = Page::Drums;
                Vec::new()
            }
            89 if ch == 0 => {
                self.page = Page::User;
                if panel.focus > 1 {
                    vec![Action::Focus(0)]
                } else {
                    Vec::new()
                }
            }
            91 if ch == 0 => vec![Action::Play],
            93 if ch == 0 && panel.transport.song_mode => {
                vec![Action::Record(!panel.transport.recording)]
            }
            99 if ch == 0 => self.tap_tempo(at),
            100 | 101 if ch == 0 && panel.transport.song_mode => {
                let start = BAR * (panel.transport.position / BAR);
                let at = if note == 100 {
                    start.saturating_sub(10 * BAR)
                } else {
                    (start + 10 * BAR).min(MAX_POS)
                };
                vec![Action::Locate(at as u32)]
            }
            _ => Vec::new(),
        }
    }

    fn track_button(
        &mut self,
        track: u8,
        note: u8,
        panel: &Panel,
        snapshot: &Snapshot,
    ) -> Vec<Action> {
        match (track, note) {
            // Channels 1-4: A/B is Dist, S is PCF routing, Record is Comp routing.
            (0..=3, 66) => vec![Action::MixerChannel {
                channel: track,
                field: 4,
                value: u8::from(snapshot.mixer.channels[track as usize].dist == 0),
            }],
            (0..=3, 49) => vec![Action::MixerGlobal {
                id: 2,
                value: if snapshot.mixer.pcf_id == track + 1 {
                    0
                } else {
                    track + 1
                },
            }],
            (0..=3, 48) => vec![Action::MixerGlobal {
                id: 1,
                value: if snapshot.mixer.comp_id == track + 2 {
                    0
                } else {
                    track + 2
                },
            }],
            // Channels 5-8: channel number toggles Delay, Dist, PCF and Comp.
            (4, 51) => toggle_effect(panel, "delay.on", Device::Delay),
            (5, 51) => toggle_effect(panel, "dist.on", Device::Distortion),
            (6, 51) => toggle_effect(panel, "pcf.on", Device::Pcf),
            (7, 51) => toggle_effect(panel, "comp.on", Device::Compressor),
            // A/B on Delay and PCF toggles Triplet and Mode.
            (4, 66) => {
                let on = panel.value("delay.triplet").unwrap_or(0) != 0;
                cc_action(101, if on { 0 } else { 127 })
            }
            (6, 66) => {
                let on = panel.value("pcf.mode").unwrap_or(0) != 0;
                cc_action(95, if on { 0 } else { 127 })
            }
            (_, 50) if self.page == Page::Mixer && track < 4 => vec![Action::MixerChannel {
                channel: track,
                field: 0,
                value: u8::from(snapshot.mixer.channels[track as usize].enabled == 0),
            }],
            (_, 51) if track < 4 => {
                if (self.page == Page::Drums && track < 2) || (self.page == Page::User && track > 1)
                {
                    return Vec::new();
                }
                if track == 2 {
                    self.drum = Drum::Tr808;
                } else if track == 3 {
                    self.drum = Drum::Tr909;
                }
                vec![Action::Focus(track)]
            }
            _ => Vec::new(),
        }
    }

    fn pad(&mut self, note: u8, panel: &Panel) -> Vec<Action> {
        let row = note / 8;
        let col = note % 8;
        // Bottom row: patterns 1..8 of the focused section (Mixer) or selected drum (Drums).
        if row == 0 {
            let (device, target_row) = self.pattern_target(panel);
            let bank = panel.rows[target_row].bank;
            return vec![Action::DeviceParam {
                device,
                ctrl: 1,
                value: bank * 8 + col,
            }];
        }
        if self.page == Page::User {
            return match row {
                1 | 2 => vec![Action::SynthStep {
                    synth: panel.focus.min(1) as u8,
                    step: note - 8,
                }],
                3 | 4 => {
                    let button = match note - 24 {
                        0..=12 => SynthButton::Key(note - 24),
                        13 => SynthButton::Accent,
                        14 => SynthButton::Slide,
                        15 => SynthButton::NotePause,
                        _ => return Vec::new(),
                    };
                    synth_tap(panel, button)
                }
                _ => Vec::new(),
            };
        }
        if self.page != Page::Drums {
            return Vec::new();
        }
        let device = self.drum.device();
        match row {
            // Two middle rows: steps 1..16 of the selected instrument.
            1 | 2 => vec![Action::DrumStep {
                device,
                step: note - 8,
            }],
            // Top two rows: the twelve instruments.
            3 | 4 => {
                let index = note - 24;
                if index < 12 {
                    vec![Action::Instrument { device, index }]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn cc(&mut self, ch: u8, cc: u8, value: u8, panel: &Panel, snapshot: &Snapshot) -> Vec<Action> {
        if ch == 0 && cc == 13 {
            return self.tempo_step(value, snapshot);
        }
        match (ch, cc) {
            // Faders 1-4 are section levels; the master fader is below.
            (0..=3, 7) => vec![Action::MixerChannel {
                channel: ch,
                field: 1,
                value,
            }],
            // Strips 5-8: Delay feedback/pan, PCF frequency/amount.
            (4, 7) => cc_action(103, value),
            (5, 7) => cc_action(102, value),
            (6, 7) => cc_action(96, value),
            (7, 7) => cc_action(98, value),
            (0, 14) => vec![Action::MixerGlobal { id: 0, value }],
            (0, 48..=51) if self.page == Page::Mixer => vec![Action::MixerChannel {
                channel: cc - 48,
                field: 2,
                value,
            }],
            // Knobs 5-8: Delay steps, PCF pattern, PCF Q and PCF decay.
            (0, 52) => cc_action(100, value),
            (0, 53) => cc_action(94, value),
            (0, 54) => cc_action(97, value),
            (0, 55) => cc_action(99, value),
            (0, 16..=23) => {
                let knob = (cc - 16) as usize;
                self.param_knob(knob, value, panel)
            }
            _ => Vec::new(),
        }
    }

    /// Tempo steps follow the previous target while the snapshot still holds the old tempo,
    /// so several clicks in one frame add up instead of all setting the same value.
    fn tempo_step(&mut self, value: u8, snapshot: &Snapshot) -> Vec<Action> {
        let delta = match value {
            1..=63 => value as i32,
            65..=127 => value as i32 - 128,
            _ => 0,
        };
        if delta == 0 {
            return Vec::new();
        }
        let current = (snapshot.tempo / 1000) as i32;
        let base = match self.tempo_target {
            Some(t) if t as i32 != current => t as i32,
            _ => current,
        };
        let next = (base + delta).clamp(20, 500) as u32;
        self.tempo_target = Some(next);
        vec![Action::Tempo(next)]
    }

    fn tap_tempo(&mut self, at: Instant) -> Vec<Action> {
        if let Some(last) = self.last_tap {
            let seconds = at.saturating_duration_since(last).as_secs_f64();
            if (0.2..=2.0).contains(&seconds) {
                let bpm = (60.0 / seconds).round().clamp(20.0, 500.0) as u32;
                self.last_tap = Some(at);
                self.tempo_target = Some(bpm);
                return vec![Action::Tempo(bpm)];
            }
        }
        self.last_tap = Some(at);
        Vec::new()
    }

    fn param_knob(&self, knob: usize, value: u8, panel: &Panel) -> Vec<Action> {
        let device = if self.page == Page::Drums {
            self.drum.device()
        } else {
            section_device(panel.focus)
        };
        let instrument = match device {
            Device::Tr808 => panel.inst808,
            Device::Tr909 => panel.inst909,
            _ => 0,
        };
        let Some(p) = params_for(device, instrument).get(knob) else {
            return Vec::new();
        };
        let value = if p.switch {
            u8::from(value >= 64)
        } else {
            value
        };
        vec![Action::DeviceParam {
            device,
            ctrl: p.ctrl,
            value,
        }]
    }

    /// Every LED message for the current state. The connection compares consecutive lists, so
    /// only changed messages are sent after the first full one.
    pub fn leds(&self, panel: &Panel, snapshot: &Snapshot) -> Vec<[u8; 3]> {
        let mut out = Vec::new();
        let mut pads = [0u8; 40];
        let mut buttons = [false; 46]; // notes 58..=103

        // Page selectors: Pan (87) is Mixer, Sends (88) is Drums, User (89) is 303.
        buttons[(87 - 58) as usize] = self.page == Page::Mixer;
        buttons[(88 - 58) as usize] = self.page == Page::Drums;
        buttons[(89 - 58) as usize] = self.page == Page::User;
        // Transport.
        buttons[(91 - 58) as usize] = snapshot.playing;
        buttons[(93 - 58) as usize] = snapshot.recording;
        // Drum machine selection; on the 303 page Device < > are octave down/up.
        if self.page != Page::User {
            buttons[(58 - 58) as usize] = self.drum == Drum::Tr808;
            buttons[(59 - 58) as usize] = self.drum == Drum::Tr909;
        }

        // Track strips: notes 48 record, 49 S, 50 activator, 51 track select, 66 A/B.
        for track in 0..8u8 {
            let activator = match track {
                0..=3 => {
                    self.page == Page::Mixer && snapshot.mixer.channels[track as usize].enabled != 0
                }
                _ => false,
            };
            let s = track < 4 && snapshot.mixer.pcf_id == track + 1;
            let record = track < 4 && snapshot.mixer.comp_id == track + 2;
            let ab = match track {
                0..=3 => snapshot.mixer.channels[track as usize].dist != 0,
                4 => panel.value("delay.triplet").unwrap_or(0) != 0,
                6 => panel.value("pcf.mode").unwrap_or(0) != 0,
                _ => false,
            };
            let select = match track {
                4 => panel.value("delay.on").unwrap_or(0) != 0,
                5 => panel.value("dist.on").unwrap_or(0) != 0,
                6 => panel.value("pcf.on").unwrap_or(0) != 0,
                7 => panel.value("comp.on").unwrap_or(0) != 0,
                _ if self.page == Page::Drums => {
                    (track == 2 && self.drum == Drum::Tr808)
                        || (track == 3 && self.drum == Drum::Tr909)
                }
                _ => track as usize == panel.focus,
            };
            for note in 48..=52u8 {
                let on = match note {
                    48 => record,
                    49 => s,
                    50 => activator,
                    51 => select,
                    _ => false,
                };
                out.push(note_msg(track, note, on));
            }
            out.push(note_msg(track, 66, ab));
        }

        // Pattern selection is available on both pages: bottom pads are patterns 1..8 and
        // scenes are banks A..D of the focused section (Mixer) or the selected drum (Drums).
        let (_, pattern_row) = self.pattern_target(panel);
        let bank = panel.rows[pattern_row].bank as usize;
        let pattern = panel.rows[pattern_row].pattern as usize;
        for col in 0..8usize {
            pads[col] = if col == pattern & 7 {
                PAD_YELLOW
            } else {
                PAD_CYAN
            };
        }
        for i in 0..4usize {
            buttons[82 + i - 58] = i == bank;
        }
        if self.page == Page::Drums {
            for step in 0..16usize {
                let on = match self.drum {
                    Drum::Tr808 => panel.steps808[panel.inst808.min(11)][step],
                    Drum::Tr909 => panel.steps909[panel.inst909.min(11)][step] != 0,
                };
                let playing = match self.drum {
                    Drum::Tr808 => panel.playing_step808 == Some(step),
                    Drum::Tr909 => panel.playing_step909 == Some(step),
                };
                pads[8 + step] = if playing && on {
                    PAD_RED
                } else if on {
                    PAD_GREEN
                } else {
                    PAD_OFF
                };
            }
            let selected = match self.drum {
                Drum::Tr808 => panel.inst808,
                Drum::Tr909 => panel.inst909,
            };
            for i in 0..12usize {
                pads[24 + i] = if i == selected { PAD_YELLOW } else { PAD_BLUE };
            }
        } else if self.page == Page::User {
            let synth = panel.focus.min(1);
            let src = &panel.synth[synth];
            let step = src.edit.min(15) as usize;
            for i in 0..16usize {
                let s = &src.patterns[pattern.min(31)][i];
                pads[8 + i] = if i == step {
                    PAD_YELLOW
                } else if !s.rest {
                    PAD_GREEN
                } else {
                    PAD_OFF
                };
            }
            let current = &src.patterns[pattern.min(31)][step];
            for key in 0..13usize {
                pads[24 + key] = if !current.rest && current.note as usize == key {
                    PAD_YELLOW
                } else {
                    PAD_BLUE
                };
            }
            pads[37] = if current.accent { PAD_GREEN } else { PAD_OFF };
            pads[38] = if current.slide { PAD_GREEN } else { PAD_OFF };
            pads[39] = if current.rest { PAD_RED } else { PAD_GREEN };
        }

        for (i, &color) in pads.iter().enumerate() {
            out.push([0x90, i as u8, color]);
        }
        for (i, &on) in buttons.iter().enumerate() {
            out.push(note_msg(0, 58 + i as u8, on));
        }

        // Knob rings: track knobs 0..3 show pan on Mixer and 4..7 show the Delay/PCF
        // parameters on both pages; device knobs show the section or instrument parameters.
        for i in 0..8u8 {
            let (style, value) = match i {
                0..=3 if self.page == Page::Mixer => (1, snapshot.mixer.channels[i as usize].pan),
                4 => (1, scale_steps(panel.value("delay.steps").unwrap_or(1))),
                5 => (1, scale_pattern(panel.value("pcf.pattern").unwrap_or(0))),
                6 => (1, panel.value("pcf.q").unwrap_or(0)),
                7 => (1, panel.value("pcf.dec").unwrap_or(0)),
                _ => (0, 0),
            };
            out.push([0xB0, 56 + i, style]);
            out.push([0xB0, 48 + i, value]);
        }
        let device = if self.page == Page::Drums {
            self.drum.device()
        } else {
            section_device(panel.focus)
        };
        let instrument = match device {
            Device::Tr808 => panel.inst808,
            Device::Tr909 => panel.inst909,
            _ => 0,
        };
        let params = params_for(device, instrument);
        for i in 0..8usize {
            let (style, value) = match params.get(i) {
                Some(p) => {
                    let v = param_value(device, p, panel);
                    (1, if p.switch && v != 0 { 127 } else { v })
                }
                None => (0, 0),
            };
            out.push([0xB0, 24 + i as u8, style]);
            out.push([0xB0, 16 + i as u8, value]);
        }
        out
    }
}

fn cc_action(cc: u8, value: u8) -> Vec<Action> {
    control_change(cc, value).into_iter().collect()
}

fn synth_tap(panel: &Panel, button: SynthButton) -> Vec<Action> {
    let synth = panel.focus.min(1) as u8;
    vec![
        Action::Synth {
            synth,
            button,
            pressed: true,
        },
        Action::Synth {
            synth,
            button,
            pressed: false,
        },
    ]
}

fn toggle_effect(panel: &Panel, id: &str, device: Device) -> Vec<Action> {
    let on = panel.value(id).unwrap_or(0) != 0;
    vec![Action::DeviceParam {
        device,
        ctrl: 0,
        value: u8::from(!on),
    }]
}

fn scale_steps(steps: u8) -> u8 {
    ((steps.clamp(1, 32) - 1) as u32 * 127 / 31) as u8
}

fn scale_pattern(pattern: u8) -> u8 {
    (pattern.clamp(0, 54) as u32 * 127 / 54) as u8
}

fn param_value(device: Device, p: &Param, panel: &Panel) -> u8 {
    let id = match (device, p.panel.strip_prefix("tb303_1.")) {
        (Device::Tb303_2, Some(rest)) => format!("tb303_2.{rest}"),
        _ => p.panel.to_string(),
    };
    panel.value(&id).unwrap_or(0)
}

fn note_msg(ch: u8, note: u8, on: bool) -> [u8; 3] {
    [0x90 | (ch & 0x0F), note, u8::from(on)]
}

fn stop_actions(panel: &Panel) -> Vec<Action> {
    let mut acts = Vec::new();
    if panel.transport.recording {
        acts.push(Action::Record(false));
    }
    if panel.transport.playing {
        acts.push(Action::Stop);
    } else {
        let at = if panel.transport.loop_start >= panel.transport.position {
            0
        } else {
            panel.transport.loop_start
        };
        acts.push(Action::Locate(at as u32));
    }
    acts
}

/// The APC40 mkII ports and controller state in the app.
pub struct Apc40 {
    controller: Controller,
    input: MidiIn,
    out_backend: Box<dyn OutBackend>,
    output: Option<Box<dyn OutConnection>>,
    enabled: bool,
    connected: bool,
    last_scan: Option<Instant>,
    /// The LED messages last sent; empty until a connection has been initialised.
    leds: Vec<[u8; 3]>,
    /// Incoming messages before this are the controller's connection-time fader/knob dump.
    ignore_before: Option<Instant>,
    packets: Vec<Packet>,
    reported_missing: bool,
    reported_error: Option<String>,
}

impl Apc40 {
    pub fn new(
        in_backend: Box<dyn InBackend>,
        out_backend: Box<dyn OutBackend>,
        wake: Option<Wake>,
    ) -> Self {
        let (mut input, _) = MidiIn::new(in_backend, InDevice::Off, wake);
        input.set_no_fallback(true);
        Apc40 {
            controller: Controller::default(),
            input,
            out_backend,
            output: None,
            enabled: false,
            connected: false,
            last_scan: None,
            leds: Vec::new(),
            ignore_before: None,
            packets: Vec::new(),
            reported_missing: false,
            reported_error: None,
        }
    }

    pub fn controller(&self) -> &Controller {
        &self.controller
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn set_enabled(&mut self, on: bool) -> Vec<String> {
        self.enabled = on;
        if !on {
            self.close();
            self.reported_missing = false;
            self.reported_error = None;
            return Vec::new();
        }
        self.scan(Instant::now())
    }

    fn close(&mut self) {
        let _ = self.input.choose(InDevice::Off);
        self.output = None;
        self.connected = false;
        self.leds.clear();
        self.ignore_before = None;
    }

    /// Looks for the controller's ports; returns status messages for the status line.
    pub fn poll(&mut self, now: Instant) -> Vec<String> {
        match self.last_scan {
            Some(t) if now.saturating_duration_since(t) < SCAN => Vec::new(),
            _ => self.scan(now),
        }
    }

    fn scan(&mut self, now: Instant) -> Vec<String> {
        self.last_scan = Some(now);
        let mut notes = Vec::new();
        if !self.enabled {
            return notes;
        }
        let input_name = match self.input.list() {
            Ok(ports) => ports
                .into_iter()
                .find(|p| midi_in::is_apc40_mk2(&p.name))
                .map(|p| p.name),
            Err(e) => {
                if let Some(m) =
                    self.note_error(format!("APC40 mkII: the inputs cannot be listed: {e}"))
                {
                    notes.push(m);
                }
                return notes;
            }
        };
        let output_port = match self.out_backend.ports() {
            Ok(ports) => ports.into_iter().find(|p| midi_in::is_apc40_mk2(&p.name)),
            Err(e) => {
                if let Some(m) =
                    self.note_error(format!("APC40 mkII: the outputs cannot be listed: {e}"))
                {
                    notes.push(m);
                }
                return notes;
            }
        };
        let (Some(input_name), Some(output_port)) = (input_name, output_port) else {
            self.close();
            if !self.reported_missing {
                notes.push("APC40 mkII: controller not connected".into());
                self.reported_missing = true;
            }
            return notes;
        };
        // Open the input only at the controller's named port; never let it fall back to Any.
        let events = if self.input.device() != &InDevice::Named(input_name.clone()) {
            self.input.choose(InDevice::Named(input_name.clone()))
        } else {
            Vec::new()
        };
        for e in events {
            if let midi_in::Event::Warning(w) = e {
                notes.push(w);
            }
        }
        if !self
            .input
            .open_names()
            .iter()
            .any(|n| *n == input_name.as_str())
        {
            self.close();
            return notes;
        }
        if self.output.is_none() {
            match self.out_backend.connect(&output_port) {
                Ok(output) => self.output = Some(output),
                Err(e) => {
                    self.close();
                    if let Some(m) = self.note_error(format!(
                        "APC40 mkII: {} cannot be opened: {e}",
                        output_port.name
                    )) {
                        notes.push(m);
                    }
                    return notes;
                }
            }
        }
        if !self.connected {
            if let Err(e) = self.send(&MODE_SYSEX) {
                self.close();
                if let Some(m) = self.note_error(e) {
                    notes.push(m);
                }
                return notes;
            }
            self.connected = true;
            self.ignore_before = Some(Instant::now() + CONNECT_SETTLE);
            self.leds.clear();
            self.reported_missing = false;
            self.reported_error = None;
            notes.push("APC40 mkII: connected".into());
        }
        notes
    }

    fn note_error(&mut self, msg: String) -> Option<String> {
        if self.reported_error.as_ref() != Some(&msg) {
            self.reported_error = Some(msg.clone());
            Some(msg)
        } else {
            None
        }
    }

    fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        match &mut self.output {
            Some(o) => o
                .send(bytes)
                .map_err(|e| format!("APC40 mkII: send failed: {e}")),
            None => Err("APC40 mkII: not connected".into()),
        }
    }

    /// Drains and translates the queued input. Warnings from scanning are returned separately by
    /// [`Apc40::poll`].
    pub fn actions(&mut self, panel: &Panel, snapshot: &Snapshot) -> Vec<Action> {
        if !self.connected {
            return Vec::new();
        }
        self.packets.clear();
        self.input.drain(&mut self.packets);
        let mut out = Vec::new();
        for p in &self.packets {
            if self.ignore_before.is_some_and(|t| p.at < t) {
                continue;
            }
            out.extend(self.controller.handle_at(p.bytes(), panel, snapshot, p.at));
        }
        out
    }

    /// Sends the LED and ring changes since the previous call.
    pub fn update_leds(&mut self, panel: &Panel, snapshot: &Snapshot) -> Result<(), String> {
        if !self.connected {
            return Ok(());
        }
        let target = self.controller.leds(panel, snapshot);
        let full = self.leds.len() != target.len();
        let mut changed = Vec::new();
        for (i, msg) in target.iter().enumerate() {
            if full || self.leds.get(i) != Some(msg) {
                changed.push(*msg);
            }
        }
        for msg in changed {
            if let Err(e) = self.send(&msg) {
                self.close();
                return Err(e);
            }
        }
        self.leds = target;
        Ok(())
    }
}

impl App {
    /// Once a frame: reconnect, translate the APC's messages and refresh its LEDs.
    pub(crate) fn apc40_frame(&mut self, ctx: &egui::Context, now: f64) {
        let Some(mut apc) = self.apc40.take() else {
            return;
        };
        let at = Instant::now();
        let notes = apc.poll(at);
        if apc.is_connected() {
            ctx.request_repaint_after(LED_REFRESH);
        }
        let snapshot = match &mut self.link {
            Some(link) => link.player().snapshot().clone(),
            None => Snapshot::default(),
        };
        let actions = apc.actions(&self.panel, &snapshot);
        if !actions.is_empty() {
            self.apply_midi_actions(&actions, now);
        }
        let led_error = apc.update_leds(&self.panel, &snapshot).err();
        self.apc40 = Some(apc);
        for n in notes {
            self.notify("apc40", n);
        }
        if let Some(e) = led_error {
            self.notify("apc40", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note_on(ch: u8, note: u8) -> [u8; 3] {
        [0x90 | ch, note, 127]
    }

    fn control(ch: u8, cc: u8, value: u8) -> [u8; 3] {
        [0xB0 | ch, cc, value]
    }

    fn led(msgs: &[[u8; 3]], status: u8, data: u8) -> Option<u8> {
        msgs.iter()
            .find(|m| m[0] == status && m[1] == data)
            .map(|m| m[2])
    }

    #[test]
    fn mixer_faders_knobs_and_master_use_the_section_controls() {
        let mut c = Controller::default();
        let panel = Panel::new();
        let snap = Snapshot::default();
        assert_eq!(
            c.handle(&control(0, 7, 99), &panel, &snap),
            vec![Action::MixerChannel {
                channel: 0,
                field: 1,
                value: 99
            }]
        );
        assert_eq!(
            c.handle(&control(4, 7, 77), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Delay,
                ctrl: 3,
                value: 77
            }]
        );
        assert_eq!(
            c.handle(&control(0, 14, 64), &panel, &snap),
            vec![Action::MixerGlobal { id: 0, value: 64 }]
        );
        assert_eq!(
            c.handle(&control(0, 48, 32), &panel, &snap),
            vec![Action::MixerChannel {
                channel: 0,
                field: 2,
                value: 32
            }]
        );
    }

    #[test]
    fn mixer_activator_toggles_the_engine_state() {
        let mut c = Controller::default();
        let panel = Panel::new();
        let mut snap = Snapshot::default();
        snap.mixer.channels[2].enabled = 1;
        assert_eq!(
            c.handle(&note_on(2, 50), &panel, &snap),
            vec![Action::MixerChannel {
                channel: 2,
                field: 0,
                value: 0
            }]
        );
        snap.mixer.channels[2].enabled = 0;
        assert_eq!(
            c.handle(&note_on(2, 50), &panel, &snap),
            vec![Action::MixerChannel {
                channel: 2,
                field: 0,
                value: 1
            }]
        );
    }

    #[test]
    fn device_knobs_follow_the_selected_section() {
        let mut c = Controller::default();
        let mut panel = Panel::new();
        let snap = Snapshot::default();
        // Focus 303-2 and turn its cutoff knob (controller 3).
        assert_eq!(
            c.handle(&note_on(1, 51), &panel, &snap),
            vec![Action::Focus(1)]
        );
        panel.focus = 1;
        assert_eq!(
            c.handle(&control(0, 18, 100), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Tb303_2,
                ctrl: 3,
                value: 100
            }]
        );
        // Waveform is a two-position switch.
        assert_eq!(
            c.handle(&control(0, 16, 70), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Tb303_2,
                ctrl: 8,
                value: 1
            }]
        );
    }

    #[test]
    fn drums_page_selects_patterns_steps_instruments_and_banks() {
        let mut c = Controller::default();
        let mut panel = Panel::new();
        let snap = Snapshot::default();
        c.handle(&note_on(0, 88), &panel, &snap);
        assert_eq!(c.page(), Page::Drums);
        // 808 is the default drum; its panel row shows bank B.
        panel.rows[2].bank = 1;
        assert_eq!(
            c.handle(&note_on(0, 3), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Tr808,
                ctrl: 1,
                value: 11
            }]
        );
        assert_eq!(
            c.handle(&note_on(0, 10), &panel, &snap),
            vec![Action::DrumStep {
                device: Device::Tr808,
                step: 2
            }]
        );
        assert_eq!(
            c.handle(&note_on(0, 35), &panel, &snap),
            vec![Action::Instrument {
                device: Device::Tr808,
                index: 11
            }]
        );
        assert!(c.handle(&note_on(0, 36), &panel, &snap).is_empty());
        assert_eq!(
            c.handle(&note_on(0, 84), &panel, &snap),
            vec![Action::Bank { row: 2, bank: 2 }]
        );
        // Device > chooses the 909 and its bank/scene row.
        assert_eq!(
            c.handle(&note_on(0, 59), &panel, &snap),
            vec![Action::Focus(3)]
        );
        assert_eq!(c.drum(), Drum::Tr909);
        assert_eq!(
            c.handle(&note_on(0, 83), &panel, &snap),
            vec![Action::Bank { row: 3, bank: 1 }]
        );
        assert_eq!(
            c.handle(&note_on(0, 8), &panel, &snap),
            vec![Action::DrumStep {
                device: Device::Tr909,
                step: 0
            }]
        );
    }

    #[test]
    fn transport_and_nudge_use_the_panel_transport() {
        let mut c = Controller::default();
        let mut panel = Panel::new();
        let snap = Snapshot::default();
        assert_eq!(c.handle(&note_on(0, 91), &panel, &snap), vec![Action::Play]);
        panel.transport.song_mode = true;
        panel.transport.recording = false;
        assert_eq!(
            c.handle(&note_on(0, 93), &panel, &snap),
            vec![Action::Record(true)]
        );
        panel.transport.playing = true;
        panel.transport.recording = true;
        assert_eq!(
            c.handle(&note_on(0, 92), &panel, &snap),
            vec![Action::Record(false), Action::Stop]
        );
        panel.transport.position = 10 * BAR + 100;
        assert_eq!(
            c.handle(&note_on(0, 100), &panel, &snap),
            vec![Action::Locate(0)]
        );
        // Not in song mode, record does nothing.
        panel.transport.song_mode = false;
        assert!(c.handle(&note_on(0, 93), &panel, &snap).is_empty());
    }

    #[test]
    fn faders_and_pattern_selection_work_on_both_pages() {
        let mut c = Controller::default();
        let mut panel = Panel::new();
        let snap = Snapshot::default();
        // Mixer page: faders and pattern pads/scenes use the focused section.
        assert_eq!(
            c.handle(&control(0, 7, 90), &panel, &snap),
            vec![Action::MixerChannel {
                channel: 0,
                field: 1,
                value: 90
            }]
        );
        panel.focus = 1;
        panel.rows[1].bank = 1;
        assert_eq!(
            c.handle(&note_on(0, 3), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Tb303_2,
                ctrl: 1,
                value: 11
            }]
        );
        assert_eq!(
            c.handle(&note_on(0, 84), &panel, &snap),
            vec![Action::Bank { row: 1, bank: 2 }]
        );
        // Drums page: the same fader still works; patterns use the selected drum.
        c.handle(&note_on(0, 88), &panel, &snap);
        assert_eq!(
            c.handle(&control(0, 7, 55), &panel, &snap),
            vec![Action::MixerChannel {
                channel: 0,
                field: 1,
                value: 55
            }]
        );
        panel.rows[2].bank = 0;
        assert_eq!(
            c.handle(&note_on(0, 4), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Tr808,
                ctrl: 1,
                value: 4
            }]
        );
    }

    #[test]
    fn user_page_edits_the_focused_303_pattern() {
        let mut c = Controller::default();
        let mut panel = Panel::new();
        let snap = Snapshot::default();
        panel.focus = 3;
        assert_eq!(
            c.handle(&note_on(0, 89), &panel, &snap),
            vec![Action::Focus(0)]
        );
        assert_eq!(c.page(), Page::User);
        panel.focus = 0;

        // Middle rows select the edit step; the top rows are keys and flags.
        assert_eq!(
            c.handle(&note_on(0, 11), &panel, &snap),
            vec![Action::SynthStep { synth: 0, step: 3 }]
        );
        assert_eq!(
            c.handle(&note_on(0, 31), &panel, &snap),
            vec![
                Action::Synth {
                    synth: 0,
                    button: SynthButton::Key(7),
                    pressed: true
                },
                Action::Synth {
                    synth: 0,
                    button: SynthButton::Key(7),
                    pressed: false
                },
            ]
        );
        assert_eq!(
            c.handle(&note_on(0, 37), &panel, &snap)[0],
            Action::Synth {
                synth: 0,
                button: SynthButton::Accent,
                pressed: true
            }
        );
        assert_eq!(
            c.handle(&note_on(0, 38), &panel, &snap)[0],
            Action::Synth {
                synth: 0,
                button: SynthButton::Slide,
                pressed: true
            }
        );
        assert_eq!(
            c.handle(&note_on(0, 39), &panel, &snap)[0],
            Action::Synth {
                synth: 0,
                button: SynthButton::NotePause,
                pressed: true
            }
        );
        // Device < > are octave down/up on this page.
        assert_eq!(
            c.handle(&note_on(0, 58), &panel, &snap)[0],
            Action::Synth {
                synth: 0,
                button: SynthButton::Down,
                pressed: true
            }
        );
        assert_eq!(
            c.handle(&note_on(0, 59), &panel, &snap)[0],
            Action::Synth {
                synth: 0,
                button: SynthButton::Up,
                pressed: true
            }
        );
        // Track Select 1/2 picks the 303; 3/4 are ignored here.
        assert_eq!(
            c.handle(&note_on(1, 51), &panel, &snap),
            vec![Action::Focus(1)]
        );
        panel.focus = 1;
        assert!(c.handle(&note_on(2, 51), &panel, &snap).is_empty());
        // Patterns and banks follow the focused 303.
        panel.rows[1].bank = 1;
        assert_eq!(
            c.handle(&note_on(0, 3), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Tb303_2,
                ctrl: 1,
                value: 11
            }]
        );
        assert_eq!(
            c.handle(&note_on(0, 84), &panel, &snap),
            vec![Action::Bank { row: 1, bank: 2 }]
        );
    }

    #[test]
    fn tempo_knob_and_tap_tempo_set_the_engine_tempo() {
        let mut c = Controller::default();
        let panel = Panel::new();
        let mut snap = Snapshot::default();
        snap.tempo = 140_000;
        assert_eq!(
            c.handle(&control(0, 13, 1), &panel, &snap),
            vec![Action::Tempo(141)]
        );
        // A second click in the same frame accumulates although the snapshot is still 140.
        assert_eq!(
            c.handle(&control(0, 13, 1), &panel, &snap),
            vec![Action::Tempo(142)]
        );
        // Counter-clockwise is two's complement: 127 = -1, 126 = -2.
        snap.tempo = 142_000;
        assert_eq!(
            c.handle(&control(0, 13, 127), &panel, &snap),
            vec![Action::Tempo(141)]
        );
        assert_eq!(
            c.handle(&control(0, 13, 126), &panel, &snap),
            vec![Action::Tempo(139)]
        );
        // The player command takes BPM*1000 (song msg 35), not whole BPM.
        assert!(matches!(
            Action::Tempo(141).command(),
            Some(orb_player::Command::Tempo(141_000))
        ));
        // Tap Tempo note 99: two taps half a second apart give 120 BPM.
        let at = Instant::now();
        let tap = note_on(0, 99);
        assert!(c.handle_at(&tap, &panel, &snap, at).is_empty());
        assert_eq!(
            c.handle_at(&tap, &panel, &snap, at + Duration::from_millis(500)),
            vec![Action::Tempo(120)]
        );
        // A tap too late starts a new measurement.
        assert!(
            c.handle_at(&tap, &panel, &snap, at + Duration::from_millis(3000))
                .is_empty()
        );
    }

    #[test]
    fn last_four_strips_control_the_delay_and_pcf() {
        let mut c = Controller::default();
        let panel = Panel::new();
        let mut snap = Snapshot::default();

        // Channels 1-4: A/B = Dist, S = PCF routing, Record = Comp routing.
        snap.mixer.channels[0].dist = 0;
        assert_eq!(
            c.handle(&note_on(0, 66), &panel, &snap),
            vec![Action::MixerChannel {
                channel: 0,
                field: 4,
                value: 1
            }]
        );
        snap.mixer.pcf_id = 1;
        assert_eq!(
            c.handle(&note_on(0, 49), &panel, &snap),
            vec![Action::MixerGlobal { id: 2, value: 0 }]
        );
        snap.mixer.pcf_id = 0;
        assert_eq!(
            c.handle(&note_on(0, 49), &panel, &snap),
            vec![Action::MixerGlobal { id: 2, value: 1 }]
        );
        snap.mixer.comp_id = 3;
        assert_eq!(
            c.handle(&note_on(1, 48), &panel, &snap),
            vec![Action::MixerGlobal { id: 1, value: 0 }]
        );
        snap.mixer.comp_id = 0;
        assert_eq!(
            c.handle(&note_on(1, 48), &panel, &snap),
            vec![Action::MixerGlobal { id: 1, value: 3 }]
        );

        // Faders 5-8: Delay feedback/pan, PCF frequency/amount.
        assert_eq!(
            c.handle(&control(5, 7, 80), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Delay,
                ctrl: 4,
                value: 80
            }]
        );
        assert_eq!(
            c.handle(&control(6, 7, 60), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Pcf,
                ctrl: 1,
                value: 60
            }]
        );
        assert_eq!(
            c.handle(&control(7, 7, 70), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Pcf,
                ctrl: 3,
                value: 70
            }]
        );
        // Knobs 5-8: Delay steps, PCF pattern, PCF Q, PCF decay.
        assert_eq!(
            c.handle(&control(0, 52, 64), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Delay,
                ctrl: 1,
                value: 17
            }]
        );
        assert_eq!(
            c.handle(&control(0, 53, 100), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Pcf,
                ctrl: 4,
                value: 54
            }]
        );
        assert_eq!(
            c.handle(&control(0, 54, 30), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Pcf,
                ctrl: 2,
                value: 30
            }]
        );
        assert_eq!(
            c.handle(&control(0, 55, 40), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Pcf,
                ctrl: 5,
                value: 40
            }]
        );

        // Channels 5-8: channel number toggles Delay, Dist, PCF and Comp; A/B toggles
        // Delay Triplet and PCF Mode.
        let delay_on = panel.value("delay.on").unwrap_or(0) != 0;
        assert_eq!(
            c.handle(&note_on(4, 51), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Delay,
                ctrl: 0,
                value: u8::from(!delay_on)
            }]
        );
        let triplet = panel.value("delay.triplet").unwrap_or(0) != 0;
        assert_eq!(
            c.handle(&note_on(4, 66), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Delay,
                ctrl: 2,
                value: u8::from(!triplet)
            }]
        );
        let dist_on = panel.value("dist.on").unwrap_or(0) != 0;
        assert_eq!(
            c.handle(&note_on(5, 51), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Distortion,
                ctrl: 0,
                value: u8::from(!dist_on)
            }]
        );
        let pcf_on = panel.value("pcf.on").unwrap_or(0) != 0;
        assert_eq!(
            c.handle(&note_on(6, 51), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Pcf,
                ctrl: 0,
                value: u8::from(!pcf_on)
            }]
        );
        let mode = panel.value("pcf.mode").unwrap_or(0) != 0;
        assert_eq!(
            c.handle(&note_on(6, 66), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Pcf,
                ctrl: 6,
                value: u8::from(!mode)
            }]
        );
        let comp_on = panel.value("comp.on").unwrap_or(0) != 0;
        assert_eq!(
            c.handle(&note_on(7, 51), &panel, &snap),
            vec![Action::DeviceParam {
                device: Device::Compressor,
                ctrl: 0,
                value: u8::from(!comp_on)
            }]
        );
    }

    #[test]
    fn leds_follow_page_state_and_panel_values() {
        let mut c = Controller::default();
        let mut panel = Panel::new();
        let mut snap = Snapshot::default();
        snap.mixer.channels[0].enabled = 0;
        let leds = c.leds(&panel, &snap);
        // Pan (87) is the Mixer page button, Sends (88) the Drums page button.
        assert_eq!(led(&leds, 0x90, 87), Some(1));
        assert_eq!(led(&leds, 0x90, 88), Some(0));
        // Activator 1 on channel 1 shows the section off.
        assert_eq!(led(&leds, 0x90, 50), Some(0));
        // Device> (59) would select the 909; 808 (58) is selected.
        assert_eq!(led(&leds, 0x90, 58), Some(1));
        assert_eq!(led(&leds, 0x90, 59), Some(0));

        c.handle(&note_on(0, 88), &panel, &snap);
        panel.rows[2].bank = 0;
        panel.rows[2].pattern = 0;
        panel.inst808 = 3;
        panel.steps808[3][0] = true;
        panel.steps808[3][5] = true;
        let leds = c.leds(&panel, &snap);
        assert_eq!(led(&leds, 0x90, 88), Some(1));
        // The selected pattern is yellow and the others cyan.
        assert_eq!(led(&leds, 0x90, 0), Some(PAD_YELLOW));
        assert_eq!(led(&leds, 0x90, 1), Some(PAD_CYAN));
        // Steps 1 and 6 are green; the selected instrument 4 is yellow and the others blue.
        assert_eq!(led(&leds, 0x90, 8), Some(PAD_GREEN));
        assert_eq!(led(&leds, 0x90, 13), Some(PAD_GREEN));
        assert_eq!(led(&leds, 0x90, 9), Some(PAD_OFF));
        assert_eq!(led(&leds, 0x90, 24 + 3), Some(PAD_YELLOW));
        assert_eq!(led(&leds, 0x90, 24), Some(PAD_BLUE));
        // A playing, active step is red.
        panel.playing_step808 = Some(0);
        let leds = c.leds(&panel, &snap);
        assert_eq!(led(&leds, 0x90, 8), Some(PAD_RED));
        // Scene 1 lights bank A.
        assert_eq!(led(&leds, 0x90, 82), Some(1));
        assert_eq!(led(&leds, 0x90, 83), Some(0));
    }

    #[test]
    fn output_sends_mode_sysex_and_changed_leds() {
        use std::sync::{Arc, Mutex};

        struct Out {
            ports: Vec<orb_player::midi_out::Port>,
            sent: Arc<Mutex<Vec<Vec<u8>>>>,
        }
        impl OutBackend for Out {
            fn ports(&mut self) -> Result<Vec<orb_player::midi_out::Port>, String> {
                Ok(self.ports.clone())
            }
            fn connect(
                &mut self,
                _port: &orb_player::midi_out::Port,
            ) -> Result<Box<dyn OutConnection>, String> {
                Ok(Box::new(OutConn {
                    sent: self.sent.clone(),
                }))
            }
        }
        struct OutConn {
            sent: Arc<Mutex<Vec<Vec<u8>>>>,
        }
        impl OutConnection for OutConn {
            fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
                self.sent.lock().unwrap().push(bytes.to_vec());
                Ok(())
            }
        }

        struct In {
            ports: Vec<midi_in::Port>,
            feed: Arc<Mutex<Option<midi_in::Feed>>>,
        }
        struct InConn(Arc<Mutex<Option<midi_in::Feed>>>);
        impl Drop for InConn {
            fn drop(&mut self) {
                *self.0.lock().unwrap() = None;
            }
        }
        impl InBackend for In {
            fn ports(&mut self) -> Result<Vec<midi_in::Port>, String> {
                Ok(self.ports.clone())
            }
            fn connect(
                &mut self,
                _port: &midi_in::Port,
                feed: midi_in::Feed,
            ) -> Result<midi_in::Connection, String> {
                *self.feed.lock().unwrap() = Some(feed);
                Ok(Box::new(InConn(self.feed.clone())))
            }
        }

        let sent = Arc::new(Mutex::new(Vec::new()));
        let feed = Arc::new(Mutex::new(None));
        let mut apc = Apc40::new(
            Box::new(In {
                ports: vec![midi_in::Port {
                    id: "in".into(),
                    name: "APC40 mkII".into(),
                }],
                feed: feed.clone(),
            }),
            Box::new(Out {
                ports: vec![orb_player::midi_out::Port {
                    id: "out".into(),
                    name: "APC40 mkII".into(),
                }],
                sent: sent.clone(),
            }),
            None,
        );
        apc.set_enabled(true);
        assert!(apc.is_connected());
        // The fader/knob positions the APC dumps during the mode change are ignored: fader 5
        // at maximum must not slam channel 1's delay send to maximum.
        if let Some(f) = feed.lock().unwrap().as_mut() {
            f.message(&[0xB4, 7, 127]);
        }
        assert!(apc.actions(&Panel::new(), &Snapshot::default()).is_empty());
        let first = sent.lock().unwrap().clone();
        assert_eq!(first.first().unwrap(), &MODE_SYSEX.to_vec());
        assert_eq!(first.len(), 1);
        let leds = apc.controller.leds(&Panel::new(), &Snapshot::default());
        apc.update_leds(&Panel::new(), &Snapshot::default())
            .unwrap();
        let initial_led_count = sent.lock().unwrap().len();
        assert!(initial_led_count > 100);
        apc.update_leds(&Panel::new(), &Snapshot::default())
            .unwrap();
        assert_eq!(sent.lock().unwrap().len(), initial_led_count);
        assert_eq!(apc.leds, leds);
    }
}
