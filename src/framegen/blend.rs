//! Reference backend: a straight cross-fade between the two source frames.
//!
//! It looks poor on motion (ghosting), but needs no SDK or GPU, so it is the
//! way to exercise the frame-generation pipeline and pacing anywhere.

use shadowcast_core::framegen::{FrameGenError, FrameInterpolator};

#[derive(Default)]
pub struct Blend {
    multiplier: u32,
}

impl FrameInterpolator for Blend {
    fn name(&self) -> &str {
        "blend"
    }

    fn supported_multipliers(&self) -> Vec<u32> {
        vec![2, 3, 4]
    }

    fn configure(
        &mut self,
        _width: u32,
        _height: u32,
        multiplier: u32,
    ) -> Result<(), FrameGenError> {
        self.multiplier = multiplier;
        Ok(())
    }

    fn interpolate(
        &mut self,
        prev: &[u8],
        next: &[u8],
        out: &mut [Vec<u8>],
    ) -> Result<(), FrameGenError> {
        if prev.len() != next.len() {
            return Err("frame sizes differ".into());
        }
        let m = self.multiplier.max(2);
        for (i, buf) in out.iter_mut().enumerate() {
            // Weight of `next` in 0..=256 fixed point.
            let w = ((i as u32 + 1) * 256 / m) as u16;
            let inv = 256 - w;
            for ((o, &a), &b) in buf.iter_mut().zip(prev).zip(next) {
                *o = ((a as u16 * inv + b as u16 * w) >> 8) as u8;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midpoint_is_average() {
        let mut b = Blend::default();
        b.configure(1, 1, 2).unwrap();
        let mut out = vec![vec![0u8; 4]];
        b.interpolate(&[0, 100, 200, 255], &[100, 200, 0, 255], &mut out)
            .unwrap();
        assert_eq!(out[0], vec![50, 150, 100, 255]);
    }
}
