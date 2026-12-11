//! The one map from framework gestures to the engine's undo merge.

use craft::behavior::{EditEvent, EditEvents, GestureId, Mixed};

/// The engine's merge key of gesture `id` on `what`: `"{what}#{id}"`. The engine folds every command that
/// carries the same `drag` key into one undo step.
pub(crate) fn drag_key(what: &str, id: GestureId) -> String {
    format!("{what}#{}", id.0)
}

/// The values and merge keys of an edit's events: `Begin`, `Update` and `Commit` carry the key, `Set` none, and a
/// `Cancel` carrying its `before` yields it with the same key so the engine pops the step. A `Begin` or `Cancel`
/// whose start was mixed (several values at once) yields nothing: there is no one value to run.
pub(crate) fn steps<T: Clone>(events: &EditEvents<T>, what: &str) -> Vec<(T, Option<String>)> {
    let same = |before: &Mixed<T>| match before {
        Mixed::Same(value) => Some(value.clone()),
        Mixed::Mixed => None,
    };
    events
        .iter()
        .filter_map(|event| match event {
            EditEvent::Begin { id, before, .. } => same(before).map(|value| (value, Some(drag_key(what, *id)))),
            EditEvent::Update { id, value, .. } => Some((value.clone(), Some(drag_key(what, *id)))),
            EditEvent::Commit { id, after, .. } => Some((after.clone(), Some(drag_key(what, *id)))),
            EditEvent::Cancel { id, before: Some(before), .. } => same(before).map(|value| (value, Some(drag_key(what, *id)))),
            EditEvent::Cancel { before: None, .. } => None,
            EditEvent::Set { after, .. } => Some((after.clone(), None)),
            // A step kind the framework adds later carries no value the engine knows how to merge.
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::behavior::CancelReason;

    /// Guards the `Cancel` arm: a cancel gives back the value its gesture began from under the gesture's own key, so
    /// the engine (which pops a step that is back where it began) undoes the drag; a mixed start or none gives nothing,
    /// so no command runs with a made-up value.
    #[test]
    fn a_cancelled_gesture_gives_back_its_start_under_the_same_key_only_when_it_began_from_one_value() {
        let id = GestureId::new(7);
        // A `Begin` and its `Cancel` in one pass fold to nothing, so each is a pass of its own.
        let began: EditEvents<f64> = EditEvent::begin(id, Mixed::Same(0.25), "Volume".into(), None).into();
        let begun = steps(&began, "rack.0.volume");
        let key = begun.first().and_then(|(_, key)| key.clone());
        assert!(key.is_some(), "the gesture's begin carries its key: {begun:?}");

        let cancelled: EditEvents<f64> = EditEvent::cancel(id, CancelReason::Escape, Some(Mixed::Same(0.25))).into();
        assert_eq!(steps(&cancelled, "rack.0.volume"), [(0.25, key.clone())], "the start value, under the gesture's key");

        let other: EditEvents<f64> = EditEvent::cancel(id.next(), CancelReason::Escape, Some(Mixed::Same(0.25))).into();
        assert_ne!(steps(&other, "rack.0.volume").first().and_then(|(_, k)| k.clone()), key, "another gesture has another key");

        for before in [None, Some(Mixed::Mixed)] {
            let cancelled: EditEvents<f64> = EditEvent::cancel(id, CancelReason::Escape, before.clone()).into();
            assert!(steps(&cancelled, "rack.0.volume").is_empty(), "a cancel from {before:?} runs nothing");
        }
    }
}
