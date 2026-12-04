//! Independent three-axis motion: the standard damped oscillator for opening,
//! and a cubic Hermite curve (current velocity to rest) for a 300 ms close.
use std::time::Instant;

const RESPONSE: f64 = 0.42;
const DAMPING: f64 = 0.8;
const CLOSE_SECONDS: f64 = 0.3;
const SPRING_LIMIT: f64 = RESPONSE * 3.0;

pub(super) struct Motion {
    value: [f64; 3],
    target: [f64; 3],
    velocity: [f64; 3],
    from: [f64; 3],
    initial_velocity: [f64; 3],
    started: Instant,
    updated: Instant,
    opening: bool,
    animating: bool,
}

impl Motion {
    pub(super) fn new(value: [f64; 3], now: Instant) -> Self {
        Self {
            value,
            target: value,
            velocity: [0.0; 3],
            from: value,
            initial_velocity: [0.0; 3],
            started: now,
            updated: now,
            opening: false,
            animating: false,
        }
    }

    pub(super) fn value(&self) -> [f64; 3] {
        self.value
    }

    pub(super) fn target(&self) -> [f64; 3] {
        self.target
    }

    pub(super) fn is_animating(&self) -> bool {
        self.animating
    }

    pub(super) fn set_target(&mut self, target: [f64; 3], opening: bool, immediate: bool, now: Instant) {
        self.step(now);
        if immediate {
            self.target = target;
            self.finish();
            return;
        }
        if target == self.target {
            return;
        }
        self.from = self.value;
        self.initial_velocity = self.velocity;
        self.target = target;
        self.started = self.updated;
        self.opening = opening;
        self.animating = true;
    }

    pub(super) fn step(&mut self, now: Instant) -> [f64; 3] {
        // A delayed event must not rewind an already rendered frame.
        self.updated = now.max(self.updated);
        if !self.animating {
            return self.value;
        }
        let elapsed = self.updated.duration_since(self.started).as_secs_f64();
        if elapsed >= if self.opening { SPRING_LIMIT } else { CLOSE_SECONDS } {
            // Also handles a long pause without integrating an enormous time step.
            self.finish();
            return self.value;
        }
        if self.opening {
            let omega = std::f64::consts::TAU / RESPONSE;
            let decay_rate = DAMPING * omega;
            let frequency = omega * (1.0 - DAMPING * DAMPING).sqrt();
            let decay = (-decay_rate * elapsed).exp();
            let (sin, cos) = (frequency * elapsed).sin_cos();
            for i in 0..3 {
                let a = self.from[i] - self.target[i];
                let b = (self.initial_velocity[i] + decay_rate * a) / frequency;
                self.value[i] = self.target[i] + decay * (a * cos + b * sin);
                self.velocity[i] = decay * (self.initial_velocity[i] * cos + (-decay_rate * b - frequency * a) * sin);
            }
            if (0..3).all(|i| (self.value[i] - self.target[i]).abs() <= 0.01 && self.velocity[i].abs() <= 0.05) {
                self.finish();
            }
        } else {
            let t = elapsed / CLOSE_SECONDS;
            let t2 = t * t;
            let t3 = t2 * t;
            for i in 0..3 {
                let delta = self.from[i] - self.target[i];
                self.value[i] = self.target[i]
                    + (2.0 * t3 - 3.0 * t2 + 1.0) * delta
                    + (t3 - 2.0 * t2 + t) * CLOSE_SECONDS * self.initial_velocity[i];
                self.velocity[i] = (6.0 * t2 - 6.0 * t) * delta / CLOSE_SECONDS
                    + (3.0 * t2 - 4.0 * t + 1.0) * self.initial_velocity[i];
            }
        }
        self.value
    }

    fn finish(&mut self) {
        self.value = self.target;
        self.velocity = [0.0; 3];
        self.animating = false;
    }
}
