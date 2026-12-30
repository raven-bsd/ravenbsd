// SPDX-License-Identifier: BSD-3-Clause
//! Master-channel Feature Unit controls. A bitmap permits probing; only
//! successful range checks and readback authorize hardware attenuation.
use raven_usb_audio::function::Alternate;
use raven_xhci::{ControlDirection, Controller, Seam};

struct Range {
    min: i16,
    max: i16,
    res: i16,
}
impl Range {
    fn value(&self, level: u8) -> Option<i16> {
        let min = i32::from(self.min);
        let max = i32::from(self.max.min(0));
        let res = i32::from(self.res);
        if min >= max || res <= 0 || min == i32::from(i16::MIN) {
            return None;
        }
        let steps = (max - min) / res;
        if steps == 0 {
            return None;
        }
        i16::try_from(min + (steps * i32::from(level.min(100)) / 100) * res).ok()
    }
}

pub struct Controls {
    control: u8,
    unit: u8,
    v2: bool,
    mute: bool,
    volume: Option<Range>,
    last: Option<(u8, bool)>,
}
impl Controls {
    fn read<S: Seam>(
        &self,
        c: &mut Controller<S>,
        selector: u8,
        request: u8,
        out: &mut [u8],
    ) -> Option<()> {
        let req = [
            0xa1,
            request,
            0,
            selector,
            self.control,
            self.unit,
            out.len() as u8,
            0,
        ];
        (c.control(req, out, ControlDirection::In).ok()? == out.len()).then_some(())
    }
    fn current(&self) -> u8 {
        if self.v2 { 1 } else { 0x81 }
    }
    fn set<S: Seam>(&self, c: &mut Controller<S>, selector: u8, value: &mut [u8]) -> Option<()> {
        let req = [
            0x21,
            1,
            0,
            selector,
            self.control,
            self.unit,
            value.len() as u8,
            0,
        ];
        c.control(req, value, ControlDirection::Out).ok()?;
        let mut check = [0; 2];
        self.read(c, selector, self.current(), &mut check[..value.len()])?;
        (value == &check[..value.len()]).then_some(())
    }
    fn range<S: Seam>(&self, c: &mut Controller<S>) -> Option<Range> {
        let mut bytes = [0; 8];
        if self.v2 {
            self.read(c, 2, 2, &mut bytes)?;
            if bytes[..2] != [1, 0] {
                return None;
            }
        } else {
            for (i, request) in [0x82, 0x83, 0x84].into_iter().enumerate() {
                self.read(c, 2, request, &mut bytes[2 + i * 2..4 + i * 2])?;
            }
        }
        let word = |i: usize| i16::from_le_bytes([bytes[i], bytes[i + 1]]);
        let range = Range {
            min: word(2),
            max: word(4),
            res: word(6),
        };
        range.value(100)?;
        self.read(c, 2, self.current(), &mut bytes[..2])?;
        Some(range)
    }
    pub fn probe<S: Seam>(c: &mut Controller<S>, alt: &Alternate) -> Option<Self> {
        let feature = alt.feature?;
        let mut controls = Self {
            control: alt.control,
            unit: feature.unit,
            v2: alt.clock.is_some(),
            mute: false,
            volume: None,
            last: None,
        };
        if feature.mute {
            let mut state = [0];
            controls.mute = controls
                .read(c, 1, controls.current(), &mut state)
                .is_some()
                && state[0] <= 1;
        }
        if feature.volume {
            controls.volume = controls.range(c);
        }
        Some(controls)
    }
    pub fn apply<S: Seam>(&mut self, c: &mut Controller<S>, level: u8, mute: bool) -> Option<u8> {
        let mute = mute || level == 0;
        if self.last.map(|v| v.0) != Some(level)
            && let Some(range) = &self.volume
        {
            let mut bytes = range.value(level)?.to_le_bytes();
            if self.set(c, 2, &mut bytes).is_none() {
                self.volume = None;
            }
        }
        if self.mute
            && self.last.map(|v| v.1) != Some(mute)
            && self.set(c, 1, &mut [u8::from(mute)]).is_none()
        {
            self.mute = false
        }
        self.last = Some((level, mute));
        self.volume.as_ref().map(|_| level)
    }
}

#[test]
fn feature_steps_are_relative_to_minimum_and_never_boost() {
    let range = Range {
        min: -31 * 256,
        max: 10 * 256,
        res: 2 * 256,
    };
    assert_eq!(range.value(100), Some(-256));
    assert_eq!(range.value(0), Some(-31 * 256));
    assert_eq!(range.value(50), Some(-17 * 256));
    assert!(
        Range {
            min: -512,
            max: 0,
            res: 0
        }
        .value(90)
        .is_none()
    );
}
