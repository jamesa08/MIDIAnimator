// run from /src-tauri
// cargo test --test mapper_test
//
// Animation Generator's time and amplitude mappers (src/utils/mapper.rs): what they do to a note's keys, the variables
// they get, their errors, and the expressions note tables turn into

use serde_json::{json, Value};

use motionkeys::graph::executors::animation::animation_generator;
use motionkeys::graph::executors::io::Inputs;
use motionkeys::midi::MIDINote;
use motionkeys::utils::animation::{combine_curve_keys, note_curve_keys, AnimationGenerator, BlendKeyframe};
use motionkeys::utils::curve::{evaluate, Key};
use motionkeys::utils::mapper::{check_expression, mapper_variables, Mappers, NoteContext};
use motionkeys::utils::note_table::{self, Fallback, NoteTable};

// MARK: - Helpers

fn key(time: f64, value: f64) -> Value {
    json!([time, value, "linear"])
}

// a cymbal hit on location[2]: up to 1 at 0.1 s, back to rest at 0.5 s
fn hit() -> Value {
    json!([{ "channel": "location[2]", "keys": [key(0.0, 0.0), key(0.1, 1.0), key(0.5, 0.0)] }])
}

// a generator made by the node, with these inputs on top of the hit
fn generator(inputs: Value) -> Result<AnimationGenerator, String> {
    let mut all = json!({ "name": "crash", "note_on_keyframes": hit() });
    for (k, v) in inputs.as_object().unwrap() {
        all[k] = v.clone();
    }
    let inputs = Inputs::from(all.as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect::<std::collections::HashMap<_, _>>());
    let outputs = animation_generator(&inputs)?.to_json();
    Ok(serde_json::from_value(outputs["generator"].clone()).unwrap())
}

fn note(number: u8, velocity: u8, on: f64, off: f64) -> MIDINote {
    MIDINote::new(0, number, velocity, on, off)
}

// the keys every note gives on "Cymbal", combined with the generator's overlap mode
fn play(gen: &AnimationGenerator, notes: &[MIDINote], fps: Option<f64>) -> Result<Vec<BlendKeyframe>, String> {
    let mut chunks = vec![];
    for (index, n) in notes.iter().enumerate() {
        let ctx = NoteContext {
            notes,
            index: Some(index),
            fps,
        };
        chunks.extend(note_curve_keys("Cymbal", gen, n, &ctx)?);
    }
    let objects = ["Cymbal".to_string()];
    Ok(combine_curve_keys(objects.iter(), chunks)?.remove("Cymbal").unwrap())
}

// times and values rounded, curve keys are f32 so 0.1 comes back as 0.100000001
fn pairs(keys: &[BlendKeyframe]) -> Vec<(f64, f64)> {
    keys.iter().map(|k| ((k.key.time * 1e6).round() / 1e6, (k.key.value * 1e6).round() / 1e6)).collect()
}

// the value of the first key of a lone note, for reading what a variable is
fn first_value(amplitude: &str, notes: &[MIDINote], which: usize, fps: Option<f64>) -> f64 {
    let gen = generator(json!({ "amplitude_mapper": amplitude })).unwrap();
    let ctx = NoteContext {
        notes,
        index: Some(which),
        fps,
    };
    note_curve_keys("Cymbal", &gen, &notes[which], &ctx).unwrap()[0].keyframes[0].value
}

// MARK: - Cymbal choke

#[test]
fn cymbal_choke_expression_and_table_give_the_same_keys() {
    // the cymbal (46) and its choke note (52) on one cymbal: the choke's keys go to 0 and overlap next cuts the ringing
    // cymbal where the choke starts
    let notes = [note(46, 127, 0.0, 0.05), note(52, 127, 0.3, 0.35)];
    let expression = generator(json!({ "amplitude_mapper": "y if note == 46 else 0", "animation_overlap": "next" })).unwrap();
    let keys = pairs(&play(&expression, &notes, Some(24.0)).unwrap());
    assert_eq!(keys, vec![(0.0, 0.0), (0.1, 1.0), (0.3, 0.0), (0.4, 0.0), (0.8, 0.0)]);

    // the same choke from a Note Table: 46 keeps its value (x1), every other note is 0
    let table = NoteTable {
        shape: "constant".into(),
        min: 1.0,
        fallback: Fallback::Zero,
        ..Default::default()
    };
    let crash = [("Crash".to_string(), vec![46u8])].into_iter().collect();
    let text = note_table::expression(&table, &note_table::preview(&table, &crash).unwrap());
    assert_eq!(text, "y if note == 46 else 0");
    let tabled = generator(json!({ "amplitude_mapper": text, "animation_overlap": "next" })).unwrap();
    assert_eq!(pairs(&play(&tabled, &notes, Some(24.0)).unwrap()), keys);

    // without the mapper the choke would hit the cymbal again
    let plain = generator(json!({ "animation_overlap": "next" })).unwrap();
    assert_eq!(pairs(&play(&plain, &notes, Some(24.0)).unwrap())[3], (0.4, 1.0));
}

// MARK: - Time

#[test]
fn time_mapper_shifts_one_note_in_frames() {
    let notes = [note(36, 127, 0.0, 0.1), note(38, 127, 1.0, 1.1)];
    let gen = generator(json!({ "time_mapper": "x + 12 if note == 38 else x" })).unwrap();
    // 12 frames at 24 fps is half a second, the kick is left alone
    let keys = pairs(&play(&gen, &notes, Some(24.0)).unwrap());
    assert_eq!(keys, vec![(0.0, 0.0), (0.1, 1.0), (0.5, 0.0), (1.5, 0.0), (1.6, 1.0), (2.0, 0.0)]);
    // at 30 fps 12 frames is 0.4 s
    let keys = pairs(&play(&gen, &notes[1..], Some(30.0)).unwrap());
    assert_eq!(keys, vec![(1.4, 0.0), (1.5, 1.0), (1.9, 0.0)]);
    // no scene: 24 fps
    assert_eq!(pairs(&play(&gen, &notes[1..], None).unwrap())[0], (1.5, 0.0));
}

#[test]
fn time_mapper_frames_match_the_old_add_on() {
    // x is the key's frame on the reference curve: 0.1 s is frame 2.4 at 24 fps, x * 2 puts it at frame 4.8
    let gen = generator(json!({ "time_mapper": "x * 2" })).unwrap();
    let keys = pairs(&play(&gen, &[note(60, 127, 0.0, 0.1)], Some(24.0)).unwrap());
    assert_eq!(keys, vec![(0.0, 0.0), (0.2, 1.0), (1.0, 0.0)]);
}

#[test]
fn time_mapper_keys_out_of_order_are_sorted() {
    // reversing time flips the curve, the keys come out in time order
    let gen = generator(json!({ "time_mapper": "12 - x" })).unwrap();
    let keys = pairs(&play(&gen, &[note(60, 127, 1.0, 1.1)], Some(24.0)).unwrap());
    assert_eq!(keys, vec![(1.0, 0.0), (1.4, 1.0), (1.5, 0.0)]);
}

// MARK: - Order

#[test]
fn velocity_is_applied_after_the_amplitude_mapper() {
    // min(y, 0.5) caps the hit at 0.5, then velocity 64 scales it. the other way round 64/127 would be capped instead
    let gen = generator(json!({ "amplitude_mapper": "min(y, 0.5)", "velocity_intensity": 1.0 })).unwrap();
    let keys = play(&gen, &[note(60, 64, 0.0, 0.1)], Some(24.0)).unwrap();
    assert!((keys[1].key.value - 0.5 * 64.0 / 127.0).abs() < 1e-12, "{:?}", pairs(&keys));
}

#[test]
fn mappers_run_before_the_note_offset_and_anchor() {
    // x is relative to the curve: a note at 2 s with an anchor of 12 frames (0.5 s at 24 fps) still sees x = 0 for its first key
    let gen = generator(json!({ "amplitude_mapper": "x + 7", "note_on_anchor_point": 12.0 })).unwrap();
    let keys = play(&gen, &[note(60, 127, 2.0, 2.1)], Some(24.0)).unwrap();
    assert_eq!(pairs(&keys)[0], (2.5, 7.0));
}

#[test]
fn empty_mappers_change_nothing() {
    let notes = [note(60, 100, 0.0, 0.1), note(62, 50, 0.2, 0.3)];
    let plain = generator(json!({})).unwrap();
    let empty = generator(json!({ "time_mapper": "", "amplitude_mapper": "  " })).unwrap();
    let identity = generator(json!({ "time_mapper": "x", "amplitude_mapper": "y" })).unwrap();
    let keys = pairs(&play(&plain, &notes, Some(24.0)).unwrap());
    assert_eq!(pairs(&play(&empty, &notes, Some(24.0)).unwrap()), keys);
    assert_eq!(pairs(&play(&identity, &notes, Some(24.0)).unwrap()), keys);
    assert!(plain.mappers().unwrap().is_identity());
}

// MARK: - Variables

#[test]
fn variables_from_the_track() {
    // a, then b and c together while a still rings, then d alone
    let notes = [note(60, 90, 0.0, 1.0), note(62, 80, 0.5, 0.75), note(64, 70, 0.5, 2.0), note(65, 60, 3.0, 3.5)];
    let fps = Some(24.0);
    // note length and start
    assert_eq!(first_value("dur", &notes, 0, fps), 24.0);
    assert_eq!(first_value("dur_sec", &notes, 1, fps), 0.25);
    assert_eq!(first_value("t", &notes, 3, fps), 72.0);
    assert_eq!(first_value("t_sec", &notes, 3, fps), 3.0);
    assert_eq!(first_value("dur", &notes, 0, Some(30.0)), 30.0);
    // time since the previous note started, inf for the first
    assert_eq!(first_value("gap", &notes, 1, fps), 12.0);
    assert_eq!(first_value("gap", &notes, 2, fps), 0.0);
    assert_eq!(first_value("gap_sec", &notes, 3, fps), 2.5);
    assert_eq!(first_value("1 if gap == inf else 0", &notes, 0, fps), 1.0);
    // the notes around it, -1 at the ends
    assert_eq!(first_value("prev", &notes, 0, fps), -1.0);
    assert_eq!(first_value("prev", &notes, 2, fps), 62.0);
    assert_eq!(first_value("next", &notes, 2, fps), 65.0);
    assert_eq!(first_value("next", &notes, 3, fps), -1.0);
    assert_eq!(first_value("index", &notes, 2, fps), 2.0);
    // notes sounding at its start, itself included: a, b and c at 0.5 s
    assert_eq!(first_value("held", &notes, 0, fps), 1.0);
    assert_eq!(first_value("held", &notes, 1, fps), 3.0);
    assert_eq!(first_value("held", &notes, 2, fps), 3.0);
    assert_eq!(first_value("held", &notes, 3, fps), 1.0);
    // the note itself
    assert_eq!(first_value("note + vel / 1000", &notes, 1, fps), 62.08);
    assert_eq!(first_value("octave", &notes, 0, fps), 4.0);
    assert_eq!(first_value("pc", &notes, 2, fps), 4.0);
    assert_eq!(first_value("fps", &notes, 0, Some(29.97)), 29.97);
    assert_eq!(first_value("fps", &notes, 0, None), 24.0);
    // the key: its frame and seconds and value
    assert_eq!(first_value("frames + sec + y + 1", &notes, 0, fps), 1.0);
}

#[test]
fn the_index_is_found_when_it_isnt_given() {
    // chord notes start together, the right one is found by all of its fields
    let notes = [note(60, 90, 0.0, 1.0), note(64, 80, 0.0, 1.0), note(67, 70, 0.0, 1.0)];
    let gen = generator(json!({ "amplitude_mapper": "index * 10 + prev" })).unwrap();
    let ctx = NoteContext {
        notes: &notes,
        index: None,
        fps: None,
    };
    let value = note_curve_keys("Cymbal", &gen, &notes[2], &ctx).unwrap()[0].keyframes[0].value;
    assert_eq!(value, 20.0 + 64.0);
    // a note on its own: no track
    let alone = note_curve_keys("Cymbal", &gen, &notes[2], &NoteContext::default()).unwrap()[0].keyframes[0].value;
    assert_eq!(alone, -1.0);
}

// MARK: - Errors

#[test]
fn compile_errors_fail_the_generator_and_name_the_mapper() {
    assert_eq!(generator(json!({ "amplitude_mapper": "y if nte == 46 else 0" })).unwrap_err(), "Amplitude Mapper: unknown name 'nte', did you mean 'note'?");
    assert_eq!(generator(json!({ "time_mapper": "x +" })).unwrap_err(), "Time Mapper: expected a value, found the end");
    assert_eq!(generator(json!({ "time_mapper": "lambda: x" })).unwrap_err(), "Time Mapper: not supported: lambda");
    assert_eq!(generator(json!({ "time_mapper": 5 })).unwrap_err(), "Time Mapper must be text, got 5");
}

#[test]
fn run_time_errors_name_the_mapper_and_the_note() {
    let gen = generator(json!({ "amplitude_mapper": "y / (note - 46)" })).unwrap();
    assert!(play(&gen, &[note(47, 127, 0.0, 0.1)], None).is_ok());
    let error = play(&gen, &[note(46, 127, 0.0, 0.1)], None).unwrap_err();
    assert_eq!(error, "Amplitude Mapper: division by zero (note 46, key at frame 0)");
    // an index past the list
    let gen = generator(json!({ "time_mapper": "x + [0, 1][note - 60]" })).unwrap();
    assert!(play(&gen, &[note(62, 127, 0.0, 0.1)], None).unwrap_err().starts_with("Time Mapper: list index out of range"));
    // inf and NaN never become keys
    let gen = generator(json!({ "amplitude_mapper": "gap" })).unwrap();
    assert_eq!(play(&gen, &[note(60, 127, 0.0, 0.1)], None).unwrap_err(), "Amplitude Mapper: result is inf, not a finite number (note 60, key at frame 0)");
}

// MARK: - Saved data

#[test]
fn a_mapper_saved_inside_an_object_reads_its_expression() {
    // how the mappers were saved for a while
    let gen = generator(json!({ "amplitude_mapper": { "mode": "expression", "rows": [], "expression": "y * 2" } })).unwrap();
    assert_eq!(gen.amplitude_mapper, "y * 2");
}

// MARK: - Curve variables

// a bezier curve on rotation_euler[2] that doesn't start at 0: 0.5 at 0.1 s, up to 1 at 0.25 s, down to 0.25 at 0.5 s,
// with handles that aren't on their keys
fn bezier() -> Value {
    json!({ "channel": "rotation_euler[2]", "keys": [[0.1, 0.5, "bezier", 0.05, 0.5, 0.15, 0.7], [0.25, 1.0, "bezier", 0.2, 1.0, 0.3, 1.0], [0.5, 0.25, "bezier", 0.45, 0.25, 0.55, 0.25]] })
}

// a step curve on location[0]: 2 at 0.2 s, -1 at 0.4 s, 3 at 0.6 s
fn steps() -> Value {
    json!({ "channel": "location[0]", "keys": [[0.2, 2.0, "constant"], [0.4, -1.0, "constant"], [0.6, 3.0, "constant"]] })
}

// each channel's keys for one note on its own
fn note_keys(gen: &AnimationGenerator, n: &MIDINote, fps: Option<f64>) -> Result<Vec<(String, Vec<Key>)>, String> {
    let notes = [n.clone()];
    let ctx = NoteContext {
        notes: &notes,
        index: Some(0),
        fps,
    };
    Ok(note_curve_keys("Cymbal", gen, n, &ctx)?.into_iter().map(|c| (c.channel, c.keyframes)).collect())
}

fn round(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

// each key's time and value, rounded
fn points(keys: &[Key]) -> Vec<(f64, f64)> {
    keys.iter().map(|k| (round(k.time), round(k.value))).collect()
}

// the values every key of every curve gets from an amplitude mapper, by channel
fn mapped_values(curves: Value, off_curves: Value, amplitude: &str, fps: Option<f64>) -> Vec<(String, Vec<f64>)> {
    let gen = generator(json!({ "note_on_keyframes": curves, "note_off_keyframes": off_curves, "amplitude_mapper": amplitude })).unwrap();
    let keys = note_keys(&gen, &note(60, 127, 1.0, 2.0), fps).unwrap();
    keys.into_iter().map(|(channel, keys)| (channel, keys.iter().map(|k| round(k.value)).collect())).collect()
}

#[test]
fn curve_variables_on_a_bezier_and_a_step_curve() {
    // the bezier plays on note on, the steps on note off: every key of a curve sees its curve's values
    let each = |var: &str, fps: Option<f64>| -> (f64, f64) {
        let channels = mapped_values(json!([bezier()]), json!([steps()]), var, fps);
        let one = |channel: &str| {
            let values = &channels.iter().find(|(c, _)| c == channel).unwrap().1;
            assert!(values.iter().all(|v| *v == values[0]), "{}: {} isn't the same on every key: {:?}", var, channel, values);
            values[0]
        };
        (one("rotation_euler[2]"), one("location[0]"))
    };
    // first and last key times, in frames like x and in seconds
    assert_eq!(each("start", Some(30.0)), (3.0, 6.0));
    assert_eq!(each("end", Some(30.0)), (15.0, 18.0));
    assert_eq!(each("start", Some(24.0)), (2.4, 4.8));
    assert_eq!(each("end", None), (12.0, 14.4));
    assert_eq!(each("start_sec", Some(30.0)), (0.1, 0.2));
    assert_eq!(each("end_sec", Some(30.0)), (0.5, 0.6));
    // lowest and highest key values (not handles: the bezier's right handle goes to 0.7 but its keys stay 0.25 to 1), first key's value
    assert_eq!(each("lo", None), (0.25, -1.0));
    assert_eq!(each("hi", None), (1.0, 3.0));
    assert_eq!(each("rest", None), (0.5, 2.0));
    // which side the curve plays on
    assert_eq!(each("off", None), (0.0, 1.0));
}

#[test]
fn curve_variables_are_the_keys_before_mapping() {
    // the time mapper doubles every time, the amplitude mapper still sees the curve's own start and end
    let gen = generator(json!({ "note_on_keyframes": [bezier()], "time_mapper": "x * 2", "amplitude_mapper": "end - start" })).unwrap();
    let keys = note_keys(&gen, &note(60, 127, 0.0, 0.1), Some(30.0)).unwrap();
    assert_eq!(points(&keys[0].1), vec![(0.2, 12.0), (0.5, 12.0), (1.0, 12.0)]);
}

#[test]
fn curve_variables_are_worked_out_once_per_curve() {
    let gen = generator(json!({ "note_on_keyframes": [bezier(), steps()], "amplitude_mapper": "hi" })).unwrap();
    let vars = gen.curve_vars();
    // the same for every note and every copy of the generator
    assert!(std::ptr::eq(vars, gen.curve_vars()));
    assert!(std::ptr::eq(vars, gen.clone().curve_vars()));
    assert_eq!((vars[0].len(), vars[1].len()), (2, 0));
    assert_eq!((vars[0][1].lo, vars[0][1].hi, vars[0][1].rest, vars[0][1].off), (-1.0, 3.0, 2.0, false));
}

#[test]
fn start_and_end_follow_the_scene_fps() {
    // frames change with the fps, so they warn when there's no scene like x does. seconds don't
    assert!(Mappers::compile("", "y + end").unwrap().needs_fps());
    assert!(Mappers::compile("", "y + start").unwrap().needs_fps());
    assert!(!Mappers::compile("", "y + end_sec + lo + hi + rest + off").unwrap().needs_fps());
}

#[test]
fn reverse_with_end_minus_x() {
    let gen = generator(json!({ "note_on_keyframes": [bezier()], "time_mapper": "end - x" })).unwrap();
    let keys = note_keys(&gen, &note(60, 127, 1.0, 1.1), Some(24.0)).unwrap().remove(0).1;
    // end is the last key, frame 12: the last key goes to the curve's start, the first to 0.4 s (12 - 2.4 frames)
    assert_eq!(points(&keys), vec![(1.0, 0.25), (1.25, 1.0), (1.4, 0.5)]);
    // each handle comes back on its own side of its key, swapped like blender's keyframe sort swaps them
    let handles: Vec<[(f64, f64); 2]> = keys.iter().map(|k| [(round(k.left[0]), round(k.left[1])), (round(k.right[0]), round(k.right[1]))]).collect();
    assert_eq!(handles, vec![[(0.95, 0.25), (1.05, 0.25)], [(1.2, 1.0), (1.3, 1.0)], [(1.35, 0.7), (1.45, 0.5)]]);
    for k in &keys {
        assert!(k.left[0] <= k.time && k.time <= k.right[0], "{:?}", k);
    }
    // so the bezier is the same curve backwards
    let original = generator(json!({ "note_on_keyframes": [bezier()] })).unwrap();
    let original = note_keys(&original, &note(60, 127, 1.0, 1.1), Some(24.0)).unwrap().remove(0).1;
    for step in 0..=40 {
        let t = 1.0 + 0.4 * step as f64 / 40.0;
        let (got, want) = (evaluate(&keys, t).unwrap(), evaluate(&original, 1.0 + 0.5 - (t - 1.0)).unwrap());
        assert!((got - want).abs() < 1e-5, "at {} s: {} reversed, {} forwards", t, got, want);
    }
}

#[test]
fn reverse_a_step_curve() {
    // the keys turn around and keep their own interpolation, each still holds its value until the next key, like
    // mirroring keys in blender
    let gen = generator(json!({ "note_on_keyframes": [steps()], "time_mapper": "end - x" })).unwrap();
    let keys = note_keys(&gen, &note(60, 127, 0.0, 0.1), Some(24.0)).unwrap().remove(0).1;
    assert_eq!(points(&keys), vec![(0.0, 3.0), (0.2, -1.0), (0.4, 2.0)]);
}

#[test]
fn scale_around_the_rest_value() {
    // halfway between the first key's value and each key's, handles too
    let gen = generator(json!({ "note_on_keyframes": [bezier()], "amplitude_mapper": "rest + (y - rest) * 0.5" })).unwrap();
    let keys = note_keys(&gen, &note(60, 127, 0.0, 0.1), None).unwrap().remove(0).1;
    assert_eq!(keys.iter().map(|k| round(k.value)).collect::<Vec<_>>(), vec![0.5, 0.75, 0.375]);
    assert_eq!(round(keys[0].right[1]), 0.6);
}

#[test]
fn normalize_to_zero_to_one() {
    let channels = mapped_values(json!([bezier()]), json!([]), "(y - lo) / (hi - lo)", None);
    assert_eq!(channels[0].1, vec![round(1.0 / 3.0), 1.0, 0.0]);
    // a flat curve divides by zero, like any other division by zero
    let flat = json!([{ "channel": "location[2]", "keys": [key(0.0, 1.0), key(0.5, 1.0)] }]);
    let gen = generator(json!({ "note_on_keyframes": flat, "amplitude_mapper": "(y - lo) / (hi - lo)" })).unwrap();
    assert_eq!(note_keys(&gen, &note(60, 127, 0.0, 0.1), None).unwrap_err(), "Amplitude Mapper: division by zero (note 60, key at frame 0)");
}

#[test]
fn off_splits_note_on_and_note_off_curves() {
    // both curves on one channel: only the note off keys are halved
    let release = json!([{ "channel": "location[2]", "keys": [key(0.0, 1.0), key(0.25, 0.0)] }]);
    let gen = generator(json!({ "note_off_keyframes": release, "amplitude_mapper": "y * 0.5 if off else y" })).unwrap();
    let keys = note_keys(&gen, &note(60, 127, 0.0, 2.0), None).unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(points(&keys[0].1), vec![(0.0, 0.0), (0.1, 1.0), (0.5, 0.0), (2.0, 0.5), (2.25, 0.0)]);
}

#[test]
fn ch_picks_channels() {
    // == changes only the channel named
    let channels = mapped_values(json!([bezier(), hit()[0]]), json!([]), "y * 0.5 if ch == \"rotation_euler[2]\" else y", None);
    assert_eq!(channels, vec![("location[2]".to_string(), vec![0.0, 1.0, 0.0]), ("rotation_euler[2]".to_string(), vec![0.25, 0.5, 0.125])]);
    // in keeps the channels listed
    let channels = mapped_values(json!([steps(), hit()[0]]), json!([]), "y if ch in ['location[0]', 'location[1]'] else 0", None);
    assert_eq!(channels, vec![("location[0]".to_string(), vec![2.0, -1.0, 3.0]), ("location[2]".to_string(), vec![0.0, 0.0, 0.0])]);
    // a channel id is compared as the bridge sent it, a custom property's included
    let prop = json!([{ "channel": "[\"name\"]", "keys": [key(0.0, 4.0)] }]);
    assert_eq!(mapped_values(prop, json!([]), "1 if ch == '[\"name\"]' else 0", None)[0].1, vec![1.0]);
    // the fields know ch, a string can't be a mapper's result
    assert_eq!(check_expression("y * 0.5 if ch == \"rotation_euler[2]\" else y".to_string(), mapper_variables().iter().map(|v| v.to_string()).collect()), None);
    let gen = generator(json!({ "amplitude_mapper": "ch" })).unwrap();
    assert_eq!(note_keys(&gen, &note(60, 127, 0.0, 0.1), None).unwrap_err(), "Amplitude Mapper: result is str, not a number (note 60, key at frame 0)");
}

#[test]
fn momentum_points_map_with_the_curve_variables() {
    // the windup 2 frames before the hit and the recoil 3 after go through the time mapper with their curve's variables
    let base = json!({ "animation_overlap": "momentum", "overlap_windup": -2.0, "overlap_recoil": 3.0 });
    let mut moved = base.clone();
    moved["time_mapper"] = json!("x + end if ch == 'location[2]' and not off else x");
    let n = note(60, 127, 1.0, 1.1);
    let phases = |inputs: Value| {
        let gen = generator(inputs).unwrap();
        let notes = [n.clone()];
        let ctx = NoteContext {
            notes: &notes,
            index: Some(0),
            fps: Some(24.0),
        };
        note_curve_keys("Cymbal", &gen, &n, &ctx).unwrap()[0].phases.unwrap().map(round)
    };
    assert_eq!(phases(base), [round(1.0 - 2.0 / 24.0), round(1.0 + 3.0 / 24.0)]);
    // end is frame 12 (0.5 s), the points move with the keys
    assert_eq!(phases(moved), [round(1.5 - 2.0 / 24.0), round(1.5 + 3.0 / 24.0)]);
}
