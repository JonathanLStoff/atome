//! The built-in effects do not allocate once they have heard a block.
//!
//! Every one is moved, reset and run while this counts what the allocator is
//! asked for. It is a file of its own because the allocator is a program's.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use atome::plugins::atome::{self as effects, Effect};
use atome::plugins::{ParamKind, Value};

struct Counting;

thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

fn count() {
    let _ = COUNT.try_with(|count| count.set(count.get() + 1));
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        count();
        System.dealloc(pointer, layout)
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        System.realloc(pointer, layout, size)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn all() -> Vec<Box<dyn Effect>> {
    vec![
        Box::new(effects::GainEffect::new(48_000)),
        Box::new(effects::PanEffect::new(48_000)),
        Box::new(effects::WidthEffect::new(48_000)),
        Box::new(effects::FilterEffect::new(48_000)),
        Box::new(effects::EqEffect::new(48_000)),
        Box::new(effects::CompressorEffect::new(48_000)),
        Box::new(effects::LimiterEffect::new(48_000)),
        Box::new(effects::GateEffect::new(48_000)),
        Box::new(effects::SaturationEffect::new(48_000)),
        Box::new(effects::TremoloEffect::new(48_000)),
        Box::new(effects::DelayEffect::new(48_000)),
        Box::new(effects::ChorusEffect::new(48_000)),
        Box::new(effects::FlangerEffect::new(48_000)),
        Box::new(effects::ReverbEffect::new(48_000)),
        Box::new(effects::PolarityEffect::new(48_000)),
        Box::new(effects::PhaserEffect::new(48_000)),
        Box::new(effects::DeEsserEffect::new(48_000)),
    ]
}

#[test]
fn no_effect_allocates_while_it_runs() {
    let effects = all();
    assert_eq!(effects.len(), effects::kinds().len(), "an effect is missing here");
    let mut block = vec![0.25_f32; 1024];

    for (mut effect, kind) in effects.into_iter().zip(effects::kinds()) {
        let ranges: Vec<_> = effect.schema().iter().map(|spec| (spec.min, spec.max)).collect();
        effect.process(&mut block, 2);

        let before = COUNT.with(Cell::get);
        for round in 0..3 {
            for (index, (min, max)) in ranges.iter().enumerate() {
                for share in [0.0, 1.0, 0.3] {
                    let value = min + (max - min) * share;
                    assert!(effect.set_number(index, value as f32));
                    effect.process(&mut block, 2);
                    for sample in &mut block {
                        *sample = sample.clamp(-1.0, 1.0);
                    }
                }
            }
            if round == 1 {
                effect.reset();
            }
        }
        assert_eq!(COUNT.with(Cell::get) - before, 0, "{kind} allocated");
    }
}

#[test]
fn every_parameter_can_be_set_by_its_place() {
    for (mut effect, kind) in all().into_iter().zip(effects::kinds()) {
        let specs = effect.schema();
        for (index, spec) in specs.iter().enumerate() {
            let name = &spec.name;
            for wanted in [spec.min, spec.max] {
                assert!(effect.set_number(index, wanted as f32), "{kind}.{name}");
                let got = match effect.get(name).expect("a value") {
                    Value::Bool(flag) => f64::from(u8::from(flag)),
                    value => value.as_number().expect("a number"),
                };
                assert!((got - wanted).abs() < 1e-4, "{kind}.{name}: wrote {wanted}, read {got}");
            }
            let is_toggle = spec.kind == ParamKind::Toggle;
            let above = spec.max as f32 + 1.0;
            assert_eq!(effect.set_number(index, above), is_toggle, "{kind}.{name}");
            assert!(!effect.set_number(index, f32::NAN), "{kind}.{name}");
        }
        assert!(!effect.set_number(specs.len(), 0.0), "{kind} has one too many");
    }
}

#[test]
fn every_effect_sounds_new_after_a_reset() {
    let input: Vec<f32> = (0..18_000).map(|at| (at as f32 * 0.021).sin() * 0.7).collect();
    for (mut effect, kind) in all().into_iter().zip(effects::kinds()) {
        let mut first = input.clone();
        effect.process(&mut first, 2);
        effect.reset();
        let mut second = input.clone();
        effect.process(&mut second, 2);
        assert_eq!(first, second, "{kind}");
    }
}
