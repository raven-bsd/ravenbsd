// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Keyboard service: boot reports in, terminal byte sequences out.

use raven_usb_hid::{
    BootKeyboard, Error, KeyEvent, KeyEvents, KeyLocks, Keyboard, Layout, TerminalModes,
    TransferRing, encode_event, encode_usage,
};

use crate::console::ConsoleInput;
use crate::repeat::{Repeat, RepeatSettings};

/// Maximum held usages tracked for a detach release: six key slots plus eight modifiers.
const MAX_HELD: usize = 14;

/// A boot keyboard bound to a transfer ring and a console input queue.
pub struct KeyboardService<R: TransferRing> {
    keyboard: BootKeyboard<R>,
    console: ConsoleInput,
    repeat: Repeat,
    modes: TerminalModes,
    attached: bool,
    held: [u8; MAX_HELD],
    /// Last LED output mask accepted by the device, or `None` until the first success.
    leds_sent: Option<u8>,
}

impl<R: TransferRing> KeyboardService<R> {
    /// Wrap a transport.
    pub const fn new(ring: R) -> Self {
        Self {
            keyboard: BootKeyboard::new(ring),
            console: ConsoleInput::new(),
            repeat: Repeat::new(RepeatSettings::DEFAULT),
            modes: TerminalModes {
                application_cursor: false,
                application_keypad: false,
            },
            attached: false,
            held: [0; MAX_HELD],
            leds_sent: None,
        }
    }

    /// Wrap a transport with a selected keymap layout.
    pub const fn with_layout(ring: R, layout: Layout) -> Self {
        Self {
            keyboard: BootKeyboard::with_layout(ring, layout),
            console: ConsoleInput::new(),
            repeat: Repeat::new(RepeatSettings::DEFAULT),
            modes: TerminalModes {
                application_cursor: false,
                application_keypad: false,
            },
            attached: false,
            held: [0; MAX_HELD],
            leds_sent: None,
        }
    }

    /// Select boot protocol and validate the report descriptor.
    ///
    /// This is also the re-enumeration entry point after a detach: the keyboard state, locks and
    /// repeat are reset and the descriptor is validated again. After the descriptor is accepted,
    /// the initial LED mask is sent on a best-effort basis; a keyboard that stalls the output
    /// report still delivers input. Call [`Self::detach`] first if the stuck-key release events
    /// are needed.
    ///
    /// # Errors
    ///
    /// The descriptor/transport errors from [`BootKeyboard::init`].
    pub fn init(&mut self, report_descriptor: &[u8]) -> Result<(), Error> {
        self.attached = false;
        self.reset_state();
        self.keyboard.init(report_descriptor)?;
        self.attached = true;
        self.sync_leds();
        Ok(())
    }

    /// Mark the device absent and release every held key and modifier.
    ///
    /// The returned events are synthetic releases for the usages still held at detach; they are
    /// not queued as console bytes. The repeat is stopped, the keyboard modifiers/keys/locks are
    /// reset, and [`Self::poll_at`] returns [`Error::NotInitialized`] until a new [`Self::init`].
    /// The LED dedupe cache is cleared so the reconnect resends even an all-off mask. Detaching
    /// twice is harmless and returns no events.
    pub fn detach(&mut self) -> KeyEvents {
        let layout = self.keyboard.keyboard().layout();
        self.attached = false;
        self.repeat.clear();
        self.reset_keyboard();
        self.leds_sent = None;
        self.release_stuck(layout)
    }

    /// True while a device is attached and initialized.
    #[must_use]
    pub const fn is_attached(&self) -> bool {
        self.attached
    }

    /// Select the terminal cursor/keypad mode state used for subsequent bytes and repeats.
    pub fn set_terminal_modes(&mut self, modes: TerminalModes) {
        self.modes = modes;
    }

    /// Current terminal cursor/keypad mode state.
    #[must_use]
    pub const fn terminal_modes(&self) -> TerminalModes {
        self.modes
    }

    /// Decode one completed report and queue the pressed-key bytes.
    ///
    /// This is the S62-compatible entry point: it uses time 0 for the repeat deadline, so a
    /// caller that polls without a clock never sees repeats. Use [`Self::poll_at`] and
    /// [`Self::tick`] for auto-repeat.
    ///
    /// # Errors
    ///
    /// [`Error::NotInitialized`] before [`Self::init`], or a transport/report error.
    pub fn poll(&mut self) -> Result<usize, Error> {
        self.poll_at(0)
    }

    /// Decode one report at `now_ns` and queue the encoded pressed keys.
    ///
    /// Releases, modifiers and lock keys do not produce console bytes; a pressed key that encodes
    /// to bytes becomes the repeat key. Returns the number of bytes queued.
    ///
    /// # Errors
    ///
    /// [`Error::NotInitialized`] before [`Self::init`], or a transport/report error.
    pub fn poll_at(&mut self, now_ns: u64) -> Result<usize, Error> {
        let modes = self.modes;
        self.poll_with_modes(now_ns, || modes)
    }

    fn poll_with_modes(
        &mut self,
        now_ns: u64,
        read_modes: impl FnOnce() -> TerminalModes,
    ) -> Result<usize, Error> {
        if !self.attached {
            return Err(Error::NotInitialized);
        }
        // Retry a previously failed LED update even when no new report is waiting.
        self.sync_leds();
        let Some(events) = self.keyboard.poll()? else {
            return Ok(0);
        };
        if events.iter().any(|event| event.pressed) {
            self.modes = read_modes();
        }
        let mut queued = 0usize;
        for event in events.iter() {
            self.track(event);
            if event.pressed {
                if let Some(encoded) = encode_event(event, self.modes) {
                    for byte in encoded.as_slice() {
                        if self.console.push(*byte) {
                            queued = queued.saturating_add(1);
                        }
                    }
                    self.repeat.press(event.usage, now_ns);
                }
            } else {
                self.repeat.release(event.usage);
            }
        }
        self.sync_leds();
        Ok(queued)
    }

    /// Poll one report and emit one repeat at `now_ns`.
    ///
    /// This is the driver service-loop entry point: both the Pi 4 and generic xHCI loops use the
    /// same monotonic timestamp for the initial press deadline and typematic repeats.
    ///
    /// # Errors
    ///
    /// [`Error::NotInitialized`] before [`Self::init`], or a transport/report error.
    pub fn poll_and_tick(&mut self, now_ns: u64) -> Result<usize, Error> {
        let modes = self.modes;
        self.poll_and_tick_with_modes(now_ns, || modes)
    }

    /// Fetch console modes only for a key press or a due repeat. A held key
    /// can outlive a terminal mode change without generating another report.
    ///
    /// # Errors
    /// Propagates the same transport and initialization errors as [`Self::poll_at`].
    pub fn poll_and_tick_with_modes(
        &mut self,
        now_ns: u64,
        mut read_modes: impl FnMut() -> TerminalModes,
    ) -> Result<usize, Error> {
        let queued = self.poll_with_modes(now_ns, &mut read_modes)?;
        Ok(queued.saturating_add(self.tick_with_modes(now_ns, read_modes)))
    }

    /// Emit one auto-repeat sequence when the deadline has passed.
    pub fn tick(&mut self, now_ns: u64) -> usize {
        let modes = self.modes;
        self.tick_with_modes(now_ns, || modes)
    }

    fn tick_with_modes(
        &mut self,
        now_ns: u64,
        read_modes: impl FnOnce() -> TerminalModes,
    ) -> usize {
        if !self.attached {
            return 0;
        }
        let Some(usage) = self.repeat.tick(now_ns) else {
            return 0;
        };
        self.modes = read_modes();
        let keyboard = self.keyboard.keyboard();
        let Some(encoded) = encode_usage(
            usage,
            keyboard.layout(),
            keyboard.modifiers(),
            keyboard.locks(),
            self.modes,
        ) else {
            self.repeat.clear();
            return 0;
        };
        let mut queued = 0usize;
        for byte in encoded.as_slice() {
            if self.console.push(*byte) {
                queued = queued.saturating_add(1);
            }
        }
        queued
    }

    /// Replace the repeat rate.
    pub fn set_repeat(&mut self, settings: RepeatSettings) {
        self.repeat.set_settings(settings);
    }

    /// The repeat state.
    #[must_use]
    pub const fn repeat(&self) -> &Repeat {
        &self.repeat
    }

    /// Select the keymap layout.
    pub fn set_layout(&mut self, layout: Layout) {
        self.keyboard.set_layout(layout);
    }

    /// Drain the console input queue.
    pub fn read_console(&mut self, out: &mut [u8]) -> usize {
        self.console.read(out)
    }

    /// Bytes waiting in the console queue.
    #[must_use]
    pub fn console_len(&self) -> usize {
        self.console.len()
    }

    /// The console queue.
    #[must_use]
    pub const fn console(&self) -> &ConsoleInput {
        &self.console
    }

    /// The transport, for the xHCI binding.
    #[must_use]
    pub const fn ring(&self) -> &R {
        self.keyboard.ring()
    }

    /// The mutable transport, for hotplug and re-enumeration.
    pub const fn ring_mut(&mut self) -> &mut R {
        self.keyboard.ring_mut()
    }

    /// The keyboard model.
    #[must_use]
    pub const fn keyboard(&self) -> &BootKeyboard<R> {
        &self.keyboard
    }

    /// Synchronise the keyboard LEDs with the current Caps/Num/Scroll lock mask.
    ///
    /// The output report uses the existing `SET_REPORT` control-out path. Failures are left
    /// pending (`leds_sent` stays stale) and retried on the next poll, so an LED stall never
    /// discards key input.
    fn sync_leds(&mut self) {
        let mask = self.keyboard.keyboard().locks().leds();
        if self.leds_sent == Some(mask) {
            return;
        }
        if self.keyboard.submit_leds(mask).is_ok() {
            self.leds_sent = Some(mask);
        }
    }

    /// Reset the model state and repeat without emitting releases.
    fn reset_state(&mut self) {
        self.repeat.clear();
        self.reset_keyboard();
        self.held = [0; MAX_HELD];
        self.leds_sent = None;
    }

    /// Reset modifiers, held keys and locks while preserving the layout.
    fn reset_keyboard(&mut self) {
        let layout = self.keyboard.keyboard().layout();
        *self.keyboard.keyboard_mut() = Keyboard::with_layout(layout);
    }

    /// Track one key transition for the detach release batch.
    fn track(&mut self, event: &KeyEvent) {
        if event.pressed {
            if !self.held.contains(&event.usage)
                && let Some(slot) = self.held.iter_mut().find(|usage| **usage == 0)
            {
                *slot = event.usage;
            }
        } else if let Some(slot) = self.held.iter_mut().find(|usage| **usage == event.usage) {
            *slot = 0;
        }
    }

    /// Build synthetic releases for every held usage and clear the held set.
    fn release_stuck(&mut self, layout: Layout) -> KeyEvents {
        let mut releases = KeyEvents::default();
        for usage in self.held {
            if usage == 0 {
                continue;
            }
            if let Some(slot) = releases.events.get_mut(releases.count) {
                *slot = KeyEvent {
                    usage,
                    pressed: false,
                    modifiers: 0,
                    locks: KeyLocks::default(),
                    layout,
                };
                releases.count = releases.count.saturating_add(1);
            }
        }
        self.held = [0; MAX_HELD];
        releases
    }
}

#[cfg(test)]
#[path = "service_ut.rs"]
mod tests;
