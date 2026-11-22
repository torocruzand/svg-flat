//! Shared configuration: small limits keep each execution in the
//! microsecond-to-millisecond range so libFuzzer explores breadth, and make
//! limit-boundary code paths reachable with short inputs.
#![allow(dead_code, reason = "each target uses a subset")]

use svg_flat::{ParseOptions, RenderLimits, RenderOptions};

pub fn parse_options() -> ParseOptions {
    ParseOptions::default()
        .max_input_bytes(64 * 1024)
        .max_nodes(2_000)
        .max_depth(64)
        .max_expanded_nodes(20_000)
        .max_css_work(200_000)
}

pub fn limits() -> RenderLimits {
    RenderLimits::default()
        .max_path_edges(50_000)
        .max_layer_depth(8)
        .max_layer_bytes(4 << 20)
        .max_scene_commands(5_000)
}

pub fn render_options<'a>() -> RenderOptions<'a> {
    RenderOptions::default().limits(limits())
}

/// Consumes fuzz bytes as typed values; exhausted input yields zeros.
pub struct Bytes<'a>(pub &'a [u8]);

impl Bytes<'_> {
    pub fn u8(&mut self) -> u8 {
        match self.0.split_first() {
            Some((b, rest)) => {
                self.0 = rest;
                *b
            }
            None => 0,
        }
    }

    pub fn below(&mut self, n: u8) -> u8 {
        self.u8() % n.max(1)
    }

    pub fn f32(&mut self) -> f32 {
        // Half the time a "nice" small value, otherwise raw bits (NaN, ∞,
        // subnormals, huge magnitudes).
        if self.u8() & 1 == 0 {
            f32::from(self.u8() as i8) / 4.0
        } else {
            f32::from_le_bytes([self.u8(), self.u8(), self.u8(), self.u8()])
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
