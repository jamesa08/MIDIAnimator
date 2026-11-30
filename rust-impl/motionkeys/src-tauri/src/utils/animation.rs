use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use crate::midi::MIDINote;
use crate::scene_generics::AnimCurve;
use crate::utils::curve::{auto_handles, evaluate, sort_keys, value_and_slopes, Key};
use crate::utils::mapper::{CurveVars, Mappers, NoteContext, NoteVars};
use crate::utils::momentum::{momentum_keys, MomentumNote, SAME_HIT};

pub fn sec_to_frames(seconds: f64, fps: f64) -> f64 {
    seconds * fps
}

/// a key the scene writer writes, with the channel it goes on
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct BlendKeyframe {
    /// the bridge's channel id, `location[2]` in Blender
    pub channel: String,
    /// `[time, value, interpolation, left_time, left_value, right_time, right_value]`
    #[serde(with = "crate::utils::curve::wire_key")]
    #[schemars(with = "Vec<serde_json::Value>")]
    pub key: Key,
}

/// the output of the animation_generator node. every curve plays on its own channel
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AnimationGenerator {
    pub name: String,
    pub note_on_keyframes: Vec<AnimCurve>,
    /// frames added to the note on curves' times, like the time mapper's frames
    pub note_on_anchor_point: f64,
    pub note_off_keyframes: Vec<AnimCurve>,
    /// frames added to the note off curves' times
    pub note_off_anchor_point: f64,
    /// an expression giving each key's new time in frames, before the note's offset is added. empty changes nothing
    #[serde(default)]
    pub time_mapper: String,
    /// an expression giving each key's new value, before velocity intensity. empty changes nothing
    #[serde(default)]
    pub amplitude_mapper: String,
    pub velocity_intensity: f64,
    pub animation_overlap: String,
    /// crossfade only: seconds to ease from the old animation into the note
    #[serde(default = "default_overlap_blend")]
    pub overlap_blend: f64,
    /// momentum only: 0 to 1, how much crowded notes shrink
    #[serde(default)]
    pub overlap_dampen: f64,
    /// momentum only: dampening shrinks toward the hit's value so the hit still lands, off shrinks toward rest
    #[serde(default = "default_use_anchor_value")]
    pub overlap_use_anchor_value: bool,
    /// momentum only: frames from the hit to the windup's peak (negative) and to the recoil (positive) on the note on
    /// curves. set on the node or found on the first note on curve, unset without one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_windup: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_recoil: Option<f64>,
    /// a combined generator (Combine Animations): the generators it plays, in input order. each builds its own curve,
    /// then they go into each other with `animation_overlap` and `overlap_blend`. empty for any other generator
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<AnimationGenerator>,
    /// the mappers compiled, once for every copy of the generator
    #[serde(skip)]
    #[schemars(skip)]
    pub compiled: CompiledMappers,
}

fn default_overlap_blend() -> f64 {
    DEFAULT_OVERLAP_BLEND
}

fn default_use_anchor_value() -> bool {
    true
}

/// a generator's compiled mappers and its curves' mapper variables (note on, note off), shared by its copies. made the
/// first time they're needed, a generator read from JSON makes them again. copies are always equal, the mappers and
/// curves they come from are compared
#[derive(Clone, Default)]
pub struct CompiledMappers(Arc<OnceLock<Result<Mappers, String>>>, Arc<OnceLock<[Vec<CurveVars>; 2]>>);

impl PartialEq for CompiledMappers {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl fmt::Debug for CompiledMappers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CompiledMappers")
    }
}

impl AnimationGenerator {
    /// the time and amplitude mappers, compiled the first time. an error names the mapper
    pub fn mappers(&self) -> Result<&Mappers, String> {
        self.compiled.0.get_or_init(|| Mappers::compile(&self.time_mapper, &self.amplitude_mapper)).as_ref().map_err(String::clone)
    }

    /// the mapper variables of each note on and note off curve, in that order, worked out the first time
    pub fn curve_vars(&self) -> &[Vec<CurveVars>; 2] {
        self.compiled.1.get_or_init(|| [(&self.note_on_keyframes, false), (&self.note_off_keyframes, true)].map(|(curves, off)| curves.iter().map(|curve| CurveVars::new(curve, off)).collect()))
    }
}

/// one object's animations, each with the notes that trigger it, e.g. {"crash": [49], "ride": [51]}
/// the names key into object_map.animations
pub type ObjectMapEntry = HashMap<String, Vec<u8>>;

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ObjectMap {
    pub animations: HashMap<String, AnimationGenerator>,
    /// each object's animations and their notes, by the object's id
    pub objects: HashMap<String, ObjectMapEntry>,
}

impl ObjectMap {
    /// merges another map into this one, objects in both get the animations of both, each keeping its own notes
    pub fn merge(&mut self, other: ObjectMap) -> Result<(), String> {
        // generators are keyed by name, the same generator twice is fine but two different ones can't share a name
        for (name, generator) in other.animations {
            match self.animations.get(&name) {
                Some(existing) if *existing != generator => return Err(format!("two different animation generators are named '{}', rename one of them", name)),
                Some(_) => {}
                None => {
                    self.animations.insert(name, generator);
                }
            }
        }

        for (obj_name, entry) in other.objects {
            let merged = self.objects.entry(obj_name).or_default();
            for (anim_name, notes) in entry {
                let merged_notes = merged.entry(anim_name).or_default();
                for note in notes {
                    if !merged_notes.contains(&note) {
                        merged_notes.push(note);
                    }
                }
            }
        }
        Ok(())
    }
}

/// a generator that plays `layers`: each builds its own curve with its own overlap, then they go into the first in order
/// with `animation_overlap` (empty is add). named after them, "spring + cymbal". one is passed on as it is. Combine
/// Animations and the note map's combines both make theirs with it
pub fn combine_generators(mut layers: Vec<AnimationGenerator>, animation_overlap: &str) -> Result<AnimationGenerator, String> {
    let animation_overlap = if animation_overlap.is_empty() {
        ANIMATION_OVERLAPS[0]
    } else {
        animation_overlap
    };
    if !ANIMATION_OVERLAPS.contains(&animation_overlap) {
        return Err(format!("unknown animation overlap '{}', expected one of: {}", animation_overlap, ANIMATION_OVERLAPS.join(", ")));
    }
    if layers.len() == 1 {
        return Ok(layers.remove(0));
    }
    let names: Vec<&str> = layers.iter().map(|layer| layer.name.as_str()).filter(|name| !name.is_empty()).collect();
    Ok(AnimationGenerator {
        name: names.join(" + "),
        animation_overlap: animation_overlap.to_string(),
        overlap_blend: DEFAULT_OVERLAP_BLEND,
        overlap_use_anchor_value: true,
        layers,
        ..Default::default()
    })
}

/// the keys at the end of `key_list1` that come after `key_list2` starts, plus the last one before it
pub fn find_overlap(key_list1: &[Key], key_list2: &[Key]) -> Vec<Key> {
    if key_list1.is_empty() || key_list2.is_empty() {
        return vec![];
    }
    // key_list1 can start after key_list2 when two generators with different timing share a curve, then all of it overlaps
    let first_next = key_list2[0].time;
    let mut result = vec![];
    let mut found = false;
    for key in key_list1.iter().rev() {
        if key.time > first_next {
            found = true;
            result.push(key.clone());
        } else {
            if found {
                result.push(key.clone());
            }
            break;
        }
    }
    result.reverse();
    result
}

/// add: where the note overlaps the curve, both are added together. the handles of each key follow the other curve's
/// slope, so a curve at rest leaves the other's keys as they are
pub fn add_keyframes(inserted_keys: &mut Vec<Key>, next_keys: &mut Vec<Key>) {
    let Some(first_next) = next_keys.first().map(|key| key.time) else {
        return;
    };
    // the curve is sorted: the overlap (`find_overlap`) is its keys after the note starts and the last one before
    let after = inserted_keys.partition_point(|key| key.time <= first_next);
    // only keys from the note's earliest on move when it's sorted in, the ones before stay where they are
    let earliest = next_keys.iter().map(|key| key.time).fold(f64::INFINITY, f64::min);
    if after == inserted_keys.len() {
        let from = inserted_keys.partition_point(|key| key.time < earliest);
        inserted_keys.append(next_keys);
        inserted_keys[from..].sort_by(|a, b| a.time.total_cmp(&b.time));
        return;
    }
    let overlap = after.saturating_sub(1);

    // the inserted keys get the note's values from before they're changed below
    let original_next_keys = next_keys.clone();

    // the old curve's values into the note's keys
    for key in next_keys.iter_mut() {
        add_curve(key, &inserted_keys[overlap..]);
    }

    // the note's values into the old keys it overlaps, the curve's end from the first of them on
    let from = inserted_keys.partition_point(|key| key.time < inserted_keys[overlap].time);
    for key in inserted_keys[from..].iter_mut() {
        add_curve(key, &original_next_keys);
    }

    let from = inserted_keys.partition_point(|key| key.time < earliest).min(from);
    inserted_keys.append(next_keys);
    inserted_keys[from..].sort_by(|a, b| a.time.total_cmp(&b.time));
    inserted_keys.dedup_by(|a, b| (a.time - b.time).abs() < f64::EPSILON);
}

/// adds `other`'s value at a key to it, its handles tilt by `other`'s slope on each side
fn add_curve(key: &mut Key, other: &[Key]) {
    let (at, before, after) = value_and_slopes(other, key.time);
    key.value += at;
    key.left[1] += at + before * (key.left[0] - key.time);
    key.right[1] += at + after * (key.right[0] - key.time);
}

/// one object a note animates and the name of the animation it plays (a key into `ObjectMap::animations`),
/// the Note Targets node lists these per note number
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct NoteTarget {
    pub object: String,
    pub animation: String,
}

/// one level of a combined generator a note's keys came through: which of its inputs, and how its inputs combine
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct LayerStep {
    pub index: usize,
    pub animation_overlap: String,
    pub overlap_blend: f64,
}

/// the keyframes one note adds to one curve of an object, before overlapping notes are combined
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CurveKeys {
    pub object: String,
    /// the bridge's channel id
    pub channel: String,
    pub animation_overlap: String,
    pub overlap_blend: f64,
    /// momentum: when the note hits (its note on), seconds. unset uses the first key
    #[serde(default)]
    pub hit: Option<f64>,
    /// momentum: the generator's dampening and anchor point value
    #[serde(default)]
    pub overlap_dampen: f64,
    #[serde(default = "default_use_anchor_value")]
    pub overlap_use_anchor_value: bool,
    /// momentum: when the note's windup peaks and its recoil is, seconds. unset finds them on the keys
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phases: Option<[f64; 2]>,
    /// the animation the keys are from, its name in the object map. on one curve each animation builds its own curve
    /// and those are added
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub animation: String,
    /// where the keys are inside a combined generator: the input they came from at each level, outermost first
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<LayerStep>,
    /// in the wire form, `[time, value, interpolation]` or with the handles
    #[serde(with = "crate::utils::curve::wire_keys")]
    #[schemars(with = "Vec<Vec<serde_json::Value>>")]
    pub keyframes: Vec<Key>,
}

impl ObjectMap {
    /// which objects (and with which animation) each note number triggers, sorted by object then animation name
    pub fn note_targets(&self) -> Result<BTreeMap<u8, Vec<NoteTarget>>, String> {
        let mut targets: BTreeMap<u8, Vec<NoteTarget>> = BTreeMap::new();
        // sorted so notes on the same curve always combine in the same order
        let objects: BTreeMap<&String, &ObjectMapEntry> = self.objects.iter().collect();
        for (obj_name, entry) in objects {
            let animations: BTreeMap<&String, &Vec<u8>> = entry.iter().collect();
            for (anim_name, notes) in animations {
                self.generator(anim_name, obj_name)?;
                for &note_number in notes {
                    targets.entry(note_number).or_default().push(NoteTarget {
                        object: obj_name.clone(),
                        animation: anim_name.clone(),
                    });
                }
            }
        }
        Ok(targets)
    }

    /// the generator an object's animation name points to
    pub fn generator(&self, animation: &str, object: &str) -> Result<&AnimationGenerator, String> {
        self.animations.get(animation).ok_or_else(|| format!("object '{}' uses animation '{}', which isn't in the object map", object, animation))
    }
}

/// the keyframes a note plays on an object, through the generator's mappers, offset to the note's time and scaled by its
/// velocity. one per channel the generator's curves are on, in channel order, channels with no keys are left out.
/// `ctx` is the track around the note and the fps, for the mappers
pub fn note_curve_keys(object: &str, gen: &AnimationGenerator, note: &MIDINote, ctx: &NoteContext) -> Result<Vec<CurveKeys>, String> {
    // a combined generator plays each of its generators, the keys remember which one so they can build its curve apart
    if !gen.layers.is_empty() {
        let mut out = Vec::new();
        for (index, layer) in gen.layers.iter().enumerate() {
            for mut keys in note_curve_keys(object, layer, note, ctx)? {
                let step = LayerStep {
                    index,
                    animation_overlap: gen.animation_overlap.clone(),
                    overlap_blend: gen.overlap_blend,
                };
                keys.layers.insert(0, step);
                out.push(keys);
            }
        }
        return Ok(out);
    }

    let mappers = gen.mappers()?;
    // the note's mapper variables, held looks at the whole track so it's only counted when it's used
    let mut vars = (!mappers.is_identity()).then(|| NoteVars::new(note, ctx, mappers.uses("held")));
    let curve_vars = vars.is_some().then(|| gen.curve_vars());

    // note on and note off curves on the same channel play on the same curve
    let mut channels: BTreeMap<&str, Vec<Key>> = BTreeMap::new();
    // momentum's windup and recoil on each note on curve, where they land for this note
    let mut phases: BTreeMap<&str, [f64; 2]> = BTreeMap::new();
    // anchor points are in frames, the note's times are seconds
    let fps = ctx.fps();
    for (on, curves, offset) in [(true, &gen.note_on_keyframes, note.time_on + gen.note_on_anchor_point / fps), (false, &gen.note_off_keyframes, note.time_off + gen.note_off_anchor_point / fps)] {
        for (index, curve) in curves.iter().enumerate() {
            // the curve's own variables, for its keys and momentum's points on it
            if let (Some(vars), Some(curve_vars)) = (vars.as_mut(), curve_vars) {
                vars.set_curve(&curve_vars[usize::from(!on)][index], fps);
            }
            // seconds, not frames, so timing follows the music rather than frame numbers
            let keys = note_keyframes(curve, offset, note.velocity, gen.velocity_intensity, mappers, vars.as_mut(), ctx.fps())?;
            if let (true, Some(windup), Some(recoil), false) = (on, gen.overlap_windup, gen.overlap_recoil, curve.keys.is_empty()) {
                // the points are frames from the curve's hit, they go through the time mapper like its keys
                let hit = -gen.note_on_anchor_point / fps;
                let mut at = |frames: f64| -> Result<f64, String> {
                    let time = hit + frames / fps;
                    let value = evaluate(&curve.keys, time).unwrap_or_default();
                    let (time, _) = match vars.as_mut() {
                        Some(vars) => mappers.map(vars, time, value, fps)?,
                        None => (time, value),
                    };
                    Ok(time + offset)
                };
                phases.insert(curve.channel.as_str(), [at(windup)?, at(recoil)?]);
            }
            channels.entry(curve.channel.as_str()).or_default().extend(keys);
        }
    }

    // a time mapper can put keys out of order, sorting puts them back
    Ok(channels
        .into_iter()
        .filter(|(_, keyframes)| !keyframes.is_empty())
        .map(|(channel, mut keyframes)| {
            keyframes.sort_by(|a, b| a.time.total_cmp(&b.time));
            CurveKeys {
                object: object.to_string(),
                channel: channel.to_string(),
                animation_overlap: gen.animation_overlap.clone(),
                overlap_blend: gen.overlap_blend,
                hit: Some(note.time_on),
                overlap_dampen: gen.overlap_dampen,
                overlap_use_anchor_value: gen.overlap_use_anchor_value,
                phases: phases.get(channel).copied(),
                animation: String::new(),
                layers: Vec::new(),
                keyframes,
            }
        })
        .collect())
}

/// runs a generator curve's keys through its mappers, offsets them to a note's time and scales them by its velocity, in
/// that order like the old add-on. the handles go through the same, so they keep their shape. `vars` is `None` when
/// there are no mappers
fn note_keyframes(curve: &AnimCurve, offset: f64, velocity: u8, velocity_intensity: f64, mappers: &Mappers, mut vars: Option<&mut NoteVars>, fps: f64) -> Result<Vec<Key>, String> {
    let scale = if velocity_intensity != 0.0 {
        velocity as f64 / 127.0 * velocity_intensity
    } else {
        1.0
    };
    let mut map = |[time, value]: [f64; 2]| -> Result<[f64; 2], String> {
        let (time, value) = match vars.as_deref_mut() {
            Some(vars) => mappers.map(vars, time, value, fps)?,
            None => (time, value),
        };
        Ok([time + offset, value * scale])
    };
    let mut keys = Vec::with_capacity(curve.keys.len());
    for key in &curve.keys {
        let [time, value] = map([key.time, key.value])?;
        let (mut left, mut right) = (map(key.left)?, map(key.right)?);
        // a time mapper that turns the curve around puts each handle on the other side, they swap back like blender's
        // keyframe sort swaps them
        if left[0] > time && right[0] < time {
            std::mem::swap(&mut left, &mut right);
        }
        keys.push(Key::with_handles(time, value, key.interpolation, left, right));
    }
    Ok(keys)
}

/// combines each curve's keys and flattens them to one list per object. every object in `objects` is in the result, ones
/// with no keys stay empty so the writer still clears them. each animation on a curve builds its own curve (`Layered`)
/// and those are added, in name order
pub fn combine_curve_keys<'a>(objects: impl Iterator<Item = &'a String>, chunks: impl IntoIterator<Item = CurveKeys>) -> Result<HashMap<String, Vec<BlendKeyframe>>, String> {
    // keys per object, then per channel, then per animation. overlap only combines keys on the same curve
    let mut obj_curves: HashMap<String, BTreeMap<String, BTreeMap<String, Layered>>> = objects.map(|name| (name.clone(), BTreeMap::new())).collect();
    for chunk in chunks {
        let animations = obj_curves.entry(chunk.object.clone()).or_default().entry(chunk.channel.clone()).or_default();
        animations.entry(chunk.animation.clone()).or_default().push(chunk);
    }

    let mut out = HashMap::new();
    for (name, curves) in obj_curves {
        let mut written = Vec::new();
        for (channel, animations) in curves {
            let mut keys = Vec::new();
            for animation in animations.into_values() {
                go_into(&mut keys, animation.play()?, "add", &OverlapSettings::default())?;
            }
            finish_keys(&mut keys);
            written.extend(keys.into_iter().map(|key| BlendKeyframe {
                channel: channel.clone(),
                key,
            }));
        }
        out.insert(name, written);
    }
    Ok(out)
}

/// one animation's keys on a curve, sorted by where they came from: a generator's own notes, or a combined generator's
/// inputs by index with how they combine
#[derive(Default)]
struct Layered {
    notes: Vec<CurveKeys>,
    inputs: BTreeMap<usize, Layered>,
    overlap: String,
    blend: f64,
}

impl Layered {
    fn push(&mut self, mut chunk: CurveKeys) {
        let mut at = self;
        for step in std::mem::take(&mut chunk.layers) {
            at.overlap = step.animation_overlap;
            at.blend = step.overlap_blend;
            at = at.inputs.entry(step.index).or_default();
        }
        at.notes.push(chunk);
    }

    /// the curve. a generator's notes go into it in order with their own overlap mode, a combined generator's inputs
    /// each build theirs and go into the first in input order with its overlap mode
    fn play(self) -> Result<Vec<Key>, String> {
        if self.inputs.is_empty() {
            return play_notes(self.notes);
        }
        // momentum needs every note's neighbors, every input's notes are one run
        if self.overlap == "momentum" {
            return Ok(momentum_keys(self.momentum_notes()));
        }
        let settings = OverlapSettings {
            blend: self.blend,
        };
        let mut curve = Vec::new();
        for input in self.inputs.into_values() {
            go_into(&mut curve, input.play()?, &self.overlap, &settings)?;
        }
        Ok(curve)
    }

    /// the notes of every input as one momentum run. notes from different inputs that hit together are added into one,
    /// so one input can't drop another's like a chord's repeats are
    fn momentum_notes(self) -> Vec<MomentumNote> {
        let mut notes: Vec<(usize, MomentumNote)> = Vec::new();
        for (index, input) in self.inputs {
            let mut chunks = Vec::new();
            input.all_notes(&mut chunks);
            notes.extend(chunks.into_iter().map(|chunk| (index, momentum_note(chunk))));
        }
        notes.sort_by(|a, b| a.1.hit.total_cmp(&b.1.hit));

        let mut run: Vec<MomentumNote> = Vec::new();
        let mut together: Vec<usize> = Vec::new();
        for (index, mut note) in notes {
            match run.last_mut() {
                Some(last) if note.hit - last.hit < SAME_HIT => {
                    if !together.contains(&index) {
                        together.push(index);
                        add_keyframes(&mut last.keys, &mut note.keys);
                    }
                }
                _ => {
                    together = vec![index];
                    run.push(note);
                }
            }
        }
        run
    }

    fn all_notes(self, out: &mut Vec<CurveKeys>) {
        out.extend(self.notes);
        for input in self.inputs.into_values() {
            input.all_notes(out);
        }
    }
}

/// one generator's notes on a curve, each going into it in order with its overlap mode. momentum looks at a note's
/// neighbors on both sides, so momentum notes in a row are collected and combined together, then added to the curve
/// like one note
fn play_notes(notes: Vec<CurveKeys>) -> Result<Vec<Key>, String> {
    let mut curve = Vec::new();
    let mut run = Vec::new();
    for mut chunk in notes {
        if chunk.animation_overlap == "momentum" {
            run.push(momentum_note(chunk));
            continue;
        }
        if !run.is_empty() {
            add_keyframes(&mut curve, &mut momentum_keys(std::mem::take(&mut run)));
        }
        let settings = OverlapSettings {
            blend: chunk.overlap_blend,
        };
        combine_keyframes(&chunk.animation_overlap, &settings, &mut curve, &mut chunk.keyframes)?;
    }
    if !run.is_empty() {
        add_keyframes(&mut curve, &mut momentum_keys(run));
    }
    Ok(curve)
}

fn momentum_note(chunk: CurveKeys) -> MomentumNote {
    let hit = chunk.hit.or(chunk.keyframes.first().map(|key| key.time)).unwrap_or_default();
    MomentumNote {
        hit,
        keys: chunk.keyframes,
        dampen: chunk.overlap_dampen,
        use_anchor_value: chunk.overlap_use_anchor_value,
        phases: chunk.phases,
    }
}

/// puts another animation's curve into a curve with an overlap mode, one stretch where it moves at a time, the way a
/// note goes in. the first one in is the curve as it is
fn go_into(curve: &mut Vec<Key>, mut other: Vec<Key>, mode: &str, settings: &OverlapSettings) -> Result<(), String> {
    if curve.is_empty() {
        *curve = other;
        return Ok(());
    }
    sort_keys(curve, TIME_EPSILON);
    sort_keys(&mut other, TIME_EPSILON);
    for mut stretch in moving_stretches(other) {
        combine_keyframes(mode, settings, curve, &mut stretch)?;
    }
    Ok(())
}

/// a curve cut where it rests into the stretches it moves in, each with the rest key on both ends like a note's keys.
/// one key that isn't at rest is a stretch of its own
fn moving_stretches(keys: Vec<Key>) -> Vec<Vec<Key>> {
    if keys.len() == 1 {
        return if is_rest(keys[0].value) {
            vec![]
        } else {
            vec![keys]
        };
    }
    let mut stretches = Vec::new();
    let mut start = None;
    for i in 0..keys.len().saturating_sub(1) {
        let moving = !(is_rest(keys[i].value) && is_rest(keys[i + 1].value));
        match (moving, start) {
            (true, None) => start = Some(i),
            (false, Some(from)) => {
                stretches.push(keys[from..=i].to_vec());
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        stretches.push(keys[from..].to_vec());
    }
    stretches
}

/// a combined curve ready to write: in time order with no two keys at the same time, and handles on the keys made
/// where notes overlap
pub fn finish_keys(keys: &mut Vec<Key>) {
    sort_keys(keys, TIME_EPSILON);
    auto_handles(keys);
}

/// the ways a note's keyframes can combine with the keyframes already on its curve, the first is the default
pub const ANIMATION_OVERLAPS: [&str; 9] = ["add", "min", "max", "prev", "next", "rvc", "prune", "crossfade", "momentum"];

/// seconds a crossfade eases over when the generator doesn't set one
pub const DEFAULT_OVERLAP_BLEND: f64 = 0.1;

/// settings some overlap modes use, each mode ignores the ones that aren't its own
#[derive(Debug, Clone, PartialEq)]
pub struct OverlapSettings {
    /// crossfade: seconds to ease from the old animation into the note
    pub blend: f64,
}

impl Default for OverlapSettings {
    fn default() -> Self {
        Self {
            blend: DEFAULT_OVERLAP_BLEND,
        }
    }
}

// values this close to 0 count as the rest value
const REST_EPSILON: f64 = 1e-9;

// keys this close in time count as the same time, notes on a grid often land right on an old key
const TIME_EPSILON: f64 = 1e-6;

// how many keys a crossfade's ease is sampled into
const CROSSFADE_STEPS: usize = 8;

/// combines a note's keyframes into the keyframes already on the curve with the given overlap mode
/// both lists must be sorted by time, `next_keys` is used up
pub fn combine_keyframes(mode: &str, settings: &OverlapSettings, inserted_keys: &mut Vec<Key>, next_keys: &mut Vec<Key>) -> Result<(), String> {
    match mode {
        "add" | "" => add_keyframes(inserted_keys, next_keys),
        "min" => extreme_keyframes(inserted_keys, next_keys, f64::min),
        "max" => extreme_keyframes(inserted_keys, next_keys, f64::max),
        "prev" => prev_keyframes(inserted_keys, next_keys),
        "next" => next_keyframes(inserted_keys, next_keys),
        "rvc" => rest_value_crossing_keyframes(inserted_keys, next_keys),
        "prune" => prune_keyframes(inserted_keys, next_keys),
        "crossfade" => crossfade_keyframes(inserted_keys, next_keys, settings.blend),
        // momentum needs every note's hit and both neighbors, combine_curve_keys does it (utils/momentum.rs). two bare key
        // lists have neither, they add
        "momentum" => add_keyframes(inserted_keys, next_keys),
        other => return Err(format!("unknown animation overlap '{}', expected one of: {}", other, ANIMATION_OVERLAPS.join(", "))),
    }
    Ok(())
}

fn is_rest(value: f64) -> bool {
    value.abs() < REST_EPSILON
}

/// the value of a curve at `time`, held past either end, 0 without keys
pub fn value_at(keys: &[Key], time: f64) -> f64 {
    evaluate(keys, time).unwrap_or(0.0)
}

// whether the segment just before (or just after) `time` moves, a segment moves unless both its keys are at rest
fn moving_near(keys: &[Key], time: f64, before: bool) -> bool {
    // the keys are sorted, only the segment ending at the first key at (or after) `time` holds it
    let i = if before {
        keys.partition_point(|k| k.time < time)
    } else {
        keys.partition_point(|k| k.time <= time)
    };
    i > 0 && i < keys.len() && !(is_rest(keys[i - 1].value) && is_rest(keys[i].value))
}

// the first key within f64::EPSILON of `time`, keys are sorted
fn key_at(keys: &[Key], time: f64) -> Option<&Key> {
    let i = keys.partition_point(|k| k.time - time <= -f64::EPSILON);
    keys.get(i).filter(|k| (k.time - time).abs() < f64::EPSILON)
}

/// whether a curve is in motion at `time`
/// false where it sits at rest, and on the key where it leaves or comes back to rest
/// a key at rest in the middle of a motion (a zero crossing) is still in motion
fn in_motion(keys: &[Key], time: f64) -> bool {
    in_motion_at(keys, time, value_at(keys, time))
}

// `in_motion` with the curve's `value` at `time` known
fn in_motion_at(keys: &[Key], time: f64, value: f64) -> bool {
    !is_rest(value) || (moving_near(keys, time, true) && moving_near(keys, time, false))
}

// index of the first key at or after `start`, keys before it are never touched by a note starting at `start`
fn split_at(keys: &[Key], start: f64) -> usize {
    keys.partition_point(|k| k.time < start)
}

/// min and max: where both curves are in motion keep the smaller (or bigger) one, elsewhere whichever one is moving
/// a curve at rest doesn't count, so a note can't be flattened by the rest value of the one before it
fn extreme_keyframes(inserted_keys: &mut Vec<Key>, next_keys: &mut Vec<Key>, pick: fn(f64, f64) -> f64) {
    let Some(start) = next_keys.first().map(|k| k.time) else {
        return;
    };
    let split = split_at(inserted_keys, start);
    // the old curve from its last key before the note, that's all that can overlap
    let old = &inserted_keys[split.saturating_sub(1)..];

    // evaluate both curves at every key time from the start of the note, each once
    let mut times: Vec<f64> = old.iter().map(|k| k.time).filter(|&t| t >= start).chain(next_keys.iter().map(|k| k.time)).collect();
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < f64::EPSILON);
    let values: Vec<(f64, f64)> = times.iter().map(|&t| (value_at(old, t), value_at(next_keys, t))).collect();

    // where both are moving and cross between two times the result switches curves, so the crossing gets a key too
    let mut crossings = vec![];
    for (w, v) in times.windows(2).zip(values.windows(2)) {
        let mid = (w[0] + w[1]) / 2.0;
        if !(in_motion(old, mid) && in_motion(next_keys, mid)) {
            continue;
        }
        let d0 = v[0].0 - v[0].1;
        let d1 = v[1].0 - v[1].1;
        if d0 * d1 < 0.0 {
            crossings.push(w[0] + (w[1] - w[0]) * d0 / (d0 - d1));
        }
    }
    let mut all = times.clone();
    all.extend(crossings);
    all.sort_by(f64::total_cmp);
    all.dedup_by(|a, b| (*a - *b).abs() < f64::EPSILON);

    let combined: Vec<Key> = all
        .iter()
        .map(|&time| {
            // a key time's values are known, a crossing's are new
            let i = times.partition_point(|t| t.total_cmp(&time).is_lt());
            let (old_value, next_value) = match times.get(i) {
                Some(t) if t.to_bits() == time.to_bits() => values[i],
                _ => (value_at(old, time), value_at(next_keys, time)),
            };
            let (value, from): (f64, Option<&[Key]>) = match (in_motion_at(old, time, old_value), in_motion_at(next_keys, time, next_value)) {
                (true, true) => {
                    let value = pick(old_value, next_value);
                    (
                        value,
                        Some(if value == old_value {
                            old
                        } else {
                            next_keys.as_slice()
                        }),
                    )
                }
                (true, false) => (old_value, Some(old)),
                (false, true) => (next_value, Some(next_keys.as_slice())),
                (false, false) => (0.0, None),
            };
            // a key of the curve that wins there stays as it is, the keys in between are made
            match from.and_then(|keys| key_at(keys, time)) {
                Some(key) => key.clone(),
                None => Key::auto(time, value),
            }
        })
        .collect();

    inserted_keys.truncate(split);
    inserted_keys.extend(combined);
    next_keys.clear();
}

/// previous: the animation already playing wins, a note that starts while it's still moving is dropped
fn prev_keyframes(inserted_keys: &mut Vec<Key>, next_keys: &mut Vec<Key>) {
    let Some(start) = next_keys.first().map(|k| k.time) else {
        return;
    };
    let old = &inserted_keys[split_at(inserted_keys, start).saturating_sub(1)..];
    let still_playing = in_motion(old, start) || old.iter().any(|k| k.time > start && !is_rest(k.value));
    if still_playing {
        next_keys.clear();
        return;
    }
    // nothing is playing, the rest keys left after the start would only zigzag with the note
    next_keyframes(inserted_keys, next_keys);
}

// index to cut the old keys at for a note starting at `start`
// an old key right on the start stays when the old curve is still moving there, like a peak landing on the next hit
fn cut_index(keys: &[Key], start: f64) -> usize {
    let split = split_at(keys, start - TIME_EPSILON);
    let on_start = keys.get(split).is_some_and(|k| k.time <= start + TIME_EPSILON);
    if on_start && in_motion(&keys[split.saturating_sub(1)..], start) {
        split + 1
    } else {
        split
    }
}

/// next: the new note wins, the old animation is cut off where the note starts
fn next_keyframes(inserted_keys: &mut Vec<Key>, next_keys: &mut Vec<Key>) {
    let Some(start) = next_keys.first().map(|k| k.time) else {
        return;
    };
    let cut = cut_index(inserted_keys, start);
    inserted_keys.truncate(cut);
    // the note's keys up to an old key that stayed would only duplicate it
    if let Some(last) = inserted_keys.last().map(|k| k.time) {
        next_keys.retain(|k| k.time > last + TIME_EPSILON);
    }
    inserted_keys.append(next_keys);
}

/// crossfade: the note takes over right away, but starts from where the old animation was and eases into its own curve over `blend` seconds
/// only the gap between the two fades out, so the note keeps its own shape and timing and the value never jumps
fn crossfade_keyframes(inserted_keys: &mut Vec<Key>, next_keys: &mut Vec<Key>, blend: f64) {
    let Some(first) = next_keys.first().cloned() else {
        return;
    };
    let start = first.time;
    let split = split_at(inserted_keys, start);
    let old = &inserted_keys[split.saturating_sub(1)..];
    if blend <= 0.0 || !in_motion(old, start) {
        return next_keyframes(inserted_keys, next_keys);
    }
    let gap = value_at(old, start) - first.value;
    let end = start + blend;

    // sample the ease evenly, plus the note's own keys inside it so its shape isn't cut short
    let mut times: Vec<f64> = (0..=CROSSFADE_STEPS).map(|i| start + blend * i as f64 / CROSSFADE_STEPS as f64).chain(next_keys.iter().map(|k| k.time).filter(|&t| t > start && t < end)).collect();
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < TIME_EPSILON);

    let faded: Vec<Key> = times
        .iter()
        .map(|&time| {
            // smoothstep from the full gap down to nothing
            let u = (time - start) / blend;
            let fade = 2.0 * u.powi(3) - 3.0 * u.powi(2) + 1.0;
            Key::auto(time, value_at(next_keys, time) + gap * fade)
        })
        .collect();

    inserted_keys.truncate(split);
    inserted_keys.extend(faded);
    inserted_keys.extend(next_keys.drain(..).filter(|k| k.time > end + TIME_EPSILON));
}

/// rest value crossing: the old animation keeps playing until it crosses its rest value, then the note plays from there
/// switching at rest means the value never jumps and the note keeps its whole shape, but it starts late while the old animation finishes
fn rest_value_crossing_keyframes(inserted_keys: &mut Vec<Key>, next_keys: &mut Vec<Key>) {
    let Some(first) = next_keys.first().cloned() else {
        return;
    };
    let start = first.time;
    let split = split_at(inserted_keys, start);
    let old = &inserted_keys[split.saturating_sub(1)..];
    if !in_motion(old, start) {
        return next_keyframes(inserted_keys, next_keys);
    }

    // walk the old curve from the note's start to where it next reaches or crosses rest
    let (mut prev_time, mut prev_value) = (start, value_at(old, start));
    let mut switch = None;
    if is_rest(prev_value) {
        // already crossing rest right at the start
        switch = Some(start);
    }
    for key in old.iter().filter(|k| k.time > start) {
        if switch.is_some() {
            break;
        }
        if is_rest(key.value) {
            switch = Some(key.time);
        } else if prev_value * key.value < 0.0 {
            switch = Some(prev_time + (key.time - prev_time) * prev_value / (prev_value - key.value));
        }
        (prev_time, prev_value) = (key.time, key.value);
    }
    // an old curve that never gets back to rest (it holds a value) has nothing to wait for, the note cuts in like next
    let Some(switch_time) = switch else {
        return next_keyframes(inserted_keys, next_keys);
    };

    // the note waits for the switch and plays whole from there
    let delay = switch_time - start;
    inserted_keys.retain(|k| k.time < switch_time - TIME_EPSILON);
    inserted_keys.extend(next_keys.drain(..).map(|k| k.moved(delay)));
}

/// keyframe pruning: the old animation is cut off where the note starts, and the note's keys leading up to its first peak are dropped
/// when they'd make the curve change direction on the way there. what's left flows straight from the old animation into the note's
/// first peak, so with Blender's smooth handles the curve's slope doesn't jump
fn prune_keyframes(inserted_keys: &mut Vec<Key>, next_keys: &mut Vec<Key>) {
    let Some(start) = next_keys.first().map(|k| k.time) else {
        return;
    };
    let split = split_at(inserted_keys, start);
    let old = &inserted_keys[split.saturating_sub(1)..];
    // nothing to smooth when the old curve is resting, or the note starts before it
    if !in_motion(old, start) || split == 0 {
        return next_keyframes(inserted_keys, next_keys);
    }
    // an old key right on the note's start (like a peak landing on the next hit) is kept as where the old curve left off
    let split = inserted_keys.partition_point(|k| k.time <= start + TIME_EPSILON);
    let from = inserted_keys[split - 1].value;
    let from_time = inserted_keys[split - 1].time;
    next_keys.retain(|k| k.time > from_time);

    // the note's first peak: the first key away from rest where the curve heads back towards rest (or its last key)
    let peak = (0..next_keys.len()).find(|&i| !is_rest(next_keys[i].value) && next_keys.get(i + 1).map_or(true, |after| (after.value - next_keys[i].value) * next_keys[i].value < 0.0));
    if let Some(peak) = peak {
        let to = next_keys[peak].value;
        let (low, high) = (from.min(to), from.max(to));
        // keep a key before the peak only if it lies strictly between where the old curve left off and the peak
        let mut index = 0;
        next_keys.retain(|k| {
            let keep = index >= peak || (low < k.value && k.value < high);
            index += 1;
            keep
        });
    }
    // cut where the note starts, not at its first key left after pruning
    inserted_keys.truncate(split);
    inserted_keys.append(next_keys);
}
