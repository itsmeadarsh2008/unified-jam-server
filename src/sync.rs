//! Cross-protocol publication.
//!
//! A mutation made by one adapter must reach listeners on the other two. The
//! originating adapter has already sent its own protocol's frames; these
//! helpers only fan out to the others. BitChord frames are built with the
//! existing wire functions, so BitChord clients see exactly the messages they
//! would have seen from a BitChord control.

use crate::clock;
use crate::hub::Room;
use crate::metrolist;
use crate::mochy;
use crate::party::{Origin, PartyState};
use crate::wire;

fn bit_watched(room: &Room) -> bool {
    room.watched(Origin::Bitchord)
}

/// Playback changed: publish a BitChord state snapshot, a Mochy timeline
/// update and a Metrolist sync state to the protocols that did not originate
/// the change.
pub fn playback_after(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    origin: Origin,
    queue_changed: bool,
) {
    let now = clock::now_ms();
    if origin != Origin::Bitchord && bit_watched(room) {
        room.broadcast(wire::state_frame_bytes(state, now));
        if queue_changed {
            room.broadcast(wire::queue_frame_bytes(state, now));
        }
    }
    if origin != Origin::Mochy {
        mochy::publish_playback(state, room);
    }
    if origin != Origin::Metrolist {
        metrolist::publish_sync_state(state, room, code);
    }
}

/// Queue changed without a playback change.
pub fn queue_after(state: &mut PartyState, room: &Room, code: &str, origin: Origin) {
    let now = clock::now_ms();
    if origin != Origin::Bitchord && bit_watched(room) {
        room.broadcast(wire::queue_frame_bytes(state, now));
    }
    if origin != Origin::Mochy {
        // Only the first upcoming track is needed; do not clone the queue.
        let next = if state.playback.queue_index >= 0 {
            state
                .playback
                .queue
                .get(state.playback.queue_index as usize + 1)
                .cloned()
        } else {
            state.playback.queue.first().cloned()
        };
        let changed = match (&state.next_track, &next) {
            (Some(a), Some(b)) => a.video_id != b.video_id,
            (None, None) => false,
            _ => true,
        };
        if changed {
            state.next_track = next;
            mochy::publish_next(state, room);
        }
    }
    if origin != Origin::Metrolist {
        metrolist::publish_sync_state(state, room, code);
    }
}

/// Member list changed.
pub fn members_after(state: &mut PartyState, room: &Room, code: &str, origin: Origin) {
    let now = clock::now_ms();
    if origin != Origin::Bitchord && bit_watched(room) {
        room.broadcast(wire::members_frame_bytes(state, now));
    }
    if origin != Origin::Mochy {
        mochy::publish_members(state, room);
    }
    if origin != Origin::Metrolist {
        metrolist::publish_sync_state(state, room, code);
    }
}

/// A member joined (already announced on the originating protocol).
pub fn after_member_join(state: &mut PartyState, room: &Room, code: &str, origin: Origin) {
    members_after(state, room, code, origin);
}

/// A member left or was removed.
pub fn member_removed_after(state: &mut PartyState, room: &Room, code: &str, origin: Origin) {
    members_after(state, room, code, origin);
}

/// The host flag moved to another member.
pub fn host_changed(state: &mut PartyState, room: &Room, code: &str, origin: Origin) {
    let now = clock::now_ms();
    if origin != Origin::Bitchord && bit_watched(room) {
        room.broadcast(wire::members_frame_bytes(state, now));
    }
    if origin != Origin::Mochy {
        // Only a Mochy socket understands the Mochy host frame; other
        // protocols learn about the host through their own messages below.
        if let Some(host) = state.host() {
            if host.origin == Origin::Mochy {
                let host_id = host.member_id.clone();
                let key = state.host_key.clone();
                room.send(&host_id, mochy::host_frame(&key));
            }
        }
        mochy::publish_members(state, room);
    }
    if origin != Origin::Metrolist {
        let host = state
            .host()
            .map(|m| (m.member_id.clone(), m.display_name.clone()));
        if let Some((id, name)) = host {
            metrolist::publish_host_changed(room, &id, &name);
        }
        metrolist::publish_sync_state(state, room, code);
    }
}

/// Put a suggested track straight into the shared upcoming queue. Used when
/// the room host speaks a protocol with no suggestion flow (BitChord).
pub fn auto_queue(
    state: &mut PartyState,
    room: &Room,
    code: &str,
    track: crate::party::Track,
    config: &crate::config::Config,
) -> bool {
    if state.playback.queue.len() >= config.max_queue_length {
        return false;
    }
    let insert_at = if state.playback.queue_index >= 0 {
        (state.playback.queue_index as usize + 1).min(state.playback.queue.len())
    } else {
        state.playback.queue.len()
    };
    state.playback.queue.insert(insert_at, track);
    state.playback.queue_seq += 1;
    state.touch();

    let now = clock::now_ms();
    if bit_watched(room) {
        room.broadcast(wire::queue_frame_bytes(state, now));
    }
    let next = if state.playback.queue_index >= 0 {
        state
            .playback
            .queue
            .get(state.playback.queue_index as usize + 1)
            .cloned()
    } else {
        state.playback.queue.first().cloned()
    };
    let changed = match (&state.next_track, &next) {
        (Some(a), Some(b)) => a.video_id != b.video_id,
        (None, None) => false,
        _ => true,
    };
    if changed {
        state.next_track = next;
        mochy::publish_next(state, room);
    }
    metrolist::publish_sync_state(state, room, code);
    true
}

/// Room settings changed (size or stage mode).
pub fn after_settings(state: &mut PartyState, room: &Room, code: &str) {
    let now = clock::now_ms();
    if bit_watched(room) {
        room.broadcast(wire::members_frame_bytes(state, now));
    }
    metrolist::publish_sync_state(state, room, code);
}

/// End a room for every connected protocol.
pub fn end_room(room: &Room, _code: &str, reason: &str, except: Option<&str>) {
    for id in room.member_ids_for(Origin::Mochy) {
        if except == Some(id.as_str()) {
            continue;
        }
        room.send(&id, mochy::bye_frame(reason));
        room.close_with(&id, 1000, reason);
    }
    for id in room.member_ids_for(Origin::Metrolist) {
        if except == Some(id.as_str()) {
            continue;
        }
        room.send(
            &id,
            metrolist::envelope(crate::pb::KICKED, &crate::pb::kicked(reason), 0),
        );
        room.close_with(&id, 1000, reason);
    }
    for id in room.member_ids_for(Origin::Bitchord) {
        if except == Some(id.as_str()) {
            continue;
        }
        room.send(&id, wire::bye_frame_bytes(reason, None));
        room.close_with(&id, 1000, reason);
    }
}
