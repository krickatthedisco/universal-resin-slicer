//! The layer scripts of `.cws`, `.zcodex` and `.zcode` files: show a
//! picture, move the plate, light it. Whatever happens between two cures
//! belongs to the second, so a script may lift before each cure, as most
//! do, or after it, as Creation Workshop does.

use super::zips::ScriptLayer;

/// The picture a script shows for a cure: a layer number (`<Slice> 12`)
/// or a file name (`M6054 "12.png"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Shown {
    Number(usize),
    Name(String),
}

/// One cure and the trip and waits since the cure before.
pub(super) struct Cure {
    pub layer: ScriptLayer,
    pub shown: Option<Shown>,
    /// The plate moved before the layer was shown: the trip follows the
    /// cure before, as Creation Workshop runs it.
    pub lift_after_cure: bool,
}

/// How a script counts.
#[derive(Clone, Copy, Debug)]
pub(super) struct Dialect {
    /// Z moves are distances until the script says `G90`.
    pub relative: bool,
    /// Feed rates are mm/min divided by this: 10 for cm/min.
    pub feed_scale: f32,
}

impl Dialect {
    /// Creation Workshop and NovaMaker: `G91` before the moves, mm/min.
    pub const CWS: Self = Self {
        relative: false,
        feed_scale: 1.0,
    };
    /// Z-SUITE: distances without saying so, mm/min.
    pub const ZSUITE: Self = Self {
        relative: true,
        feed_scale: 1.0,
    };
    /// Uniz: heights after `G90`, cm/min.
    pub const UNIZ: Self = Self {
        relative: false,
        feed_scale: 10.0,
    };
}

/// Every cure of a script, in order.
pub(super) fn cures<'a>(lines: impl Iterator<Item = &'a str>, dialect: Dialect) -> Vec<Cure> {
    let mut run = Run {
        relative: dialect.relative,
        feed_scale: dialect.feed_scale,
        ..Run::default()
    };
    for line in lines {
        run.line(line);
    }
    if run.light {
        run.close();
    }
    run.cures
}

/// Where a script has got to.
#[derive(Default)]
struct Run {
    cures: Vec<Cure>,
    /// The trip and waits toward the next cure.
    next: ScriptLayer,
    /// Waits in the dark at a height, sorted into after the lift or before
    /// the cure once the cure's height is known.
    rests: Vec<(f32, f32)>,
    shown: Option<Shown>,
    moved_unshown: bool,
    light: bool,
    relative: bool,
    feed_scale: f32,
    /// Kept in double precision: thousands of relative moves add up to it.
    z: f64,
    /// mm/min.
    feed: f32,
}

impl Run {
    fn line(&mut self, raw: &str) {
        let line = raw.trim();
        let marker = line.strip_prefix(';').unwrap_or(line).trim_start();
        if let Some(rest) = marker.strip_prefix("<Slice>") {
            // "Blank" takes the picture down.
            if let Ok(n) = rest.trim().parse::<usize>() {
                self.shown = Some(Shown::Number(n));
            }
            return;
        }
        if let Some(rest) = marker.strip_prefix("<Delay>") {
            let value = rest.trim();
            // A delay with a leading zero is the time the move before it
            // takes, not a rest.
            if value.len() > 1 && value.starts_with('0') {
                return;
            }
            if let Ok(ms) = value.parse::<f32>() {
                self.wait(ms);
            }
            return;
        }
        let code = line.split(';').next().unwrap_or("").trim();
        let Some(command) = code.split_whitespace().next() else {
            return;
        };
        let arg = |letter: char| {
            code.split_whitespace()
                .skip(1)
                .find_map(|w| {
                    w.strip_prefix(letter)
                        .or_else(|| w.strip_prefix(letter.to_ascii_lowercase()))
                })
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite())
        };
        match command.to_ascii_uppercase().as_str() {
            "G90" => self.relative = false,
            "G91" => self.relative = true,
            "G28" => self.z = 0.0,
            "G0" | "G1" => {
                if let Some(f) = arg('F') {
                    self.feed = f as f32 * self.feed_scale;
                }
                if let Some(v) = arg('Z') {
                    let to = if self.relative { self.z + v } else { v };
                    self.next.moves.push((to as f32, self.feed));
                    self.z = to;
                    if self.shown.is_none() {
                        self.moved_unshown = true;
                    }
                }
            }
            "M6054" => {
                if let Some(name) = code.split('"').nth(1).filter(|n| !n.is_empty()) {
                    self.shown = Some(Shown::Name(name.to_string()));
                }
            }
            "M106" => {
                if arg('S').is_some_and(|s| s > 0.0) {
                    self.light_on();
                } else if self.light {
                    self.close();
                }
            }
            "M107" if self.light => self.close(),
            "G4" => self.wait(arg('P').unwrap_or_else(|| arg('S').unwrap_or(0.0) * 1000.0) as f32),
            _ => {}
        }
    }

    fn wait(&mut self, ms: f32) {
        if !ms.is_finite() || ms <= 0.0 {
            return;
        }
        if self.light {
            self.next.exposure_ms += ms;
        } else {
            self.rests.push((self.z as f32, ms));
        }
    }

    fn light_on(&mut self) {
        if self.light {
            return;
        }
        self.light = true;
        // Heights are whole microns in the files.
        let z = ((self.z * 1000.0).round() / 1000.0) as f32;
        self.next.z = z;
        for (at, ms) in self.rests.drain(..) {
            if at > z + 1e-3 {
                self.next.after_lift_ms += ms;
            } else {
                self.next.before_cure_ms += ms;
            }
        }
    }

    fn close(&mut self) {
        self.light = false;
        self.cures.push(Cure {
            layer: std::mem::take(&mut self.next),
            shown: self.shown.take(),
            lift_after_cure: std::mem::take(&mut self.moved_unshown),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_pictures_and_cm_per_minute() {
        let script = "G21;\nG90;\nM106 S0;\nG28 Z0;\nM6054 \"1.png\";\nG0 Z5.05 F6;\nG4 P500;\nG0 Z0.05 F12;\nG4 P1000;\nM106 S300;\nG4 P2500;\nM106 S0;\n";
        let cures = cures(script.lines(), Dialect::UNIZ);
        assert_eq!(cures.len(), 1);
        let cure = &cures[0];
        assert_eq!(cure.shown, Some(Shown::Name("1.png".into())));
        assert!((cure.layer.z - 0.05).abs() < 1e-6);
        assert_eq!(cure.layer.exposure_ms, 2500.0);
        assert_eq!(cure.layer.after_lift_ms, 500.0);
        assert_eq!(cure.layer.before_cure_ms, 1000.0);
        // 6 cm/min is 60 mm/min.
        assert_eq!(cure.layer.moves, vec![(5.05, 60.0), (0.05, 120.0)]);
        assert!(!cure.lift_after_cure);
    }
}
