use crab_read::PackPlan;

use super::*;

const OWNER: Access = Access::Owner {
    repository: Uuid::from_u128(7),
    epoch: 19,
};

fn clone_plan() -> (FetchRequest, Box<PackPlan>) {
    let tip = ObjectId::from_hex(&[b'a'; 40]).unwrap();
    let request = FetchRequest {
        wants: vec![tip],
        done: true,
        thin_pack: true,
        ..Default::default()
    };
    let plan = PackPlan {
        wants: vec![tip],
        common_haves: vec![],
        filter: UploadPackFilter::None,
        include_tags: false,
        object_ids: vec![tip],
        versions: vec![],
        completed: None,
        shallow: vec![],
        unshallow: vec![],
    };
    (request, Box::new(plan))
}

#[test]
fn only_an_owner_with_an_explicit_plan_and_no_overlay_is_a_candidate() {
    let (request, plan) = clone_plan();
    let selection = FetchSelection::Planned(plan);
    for (access, overlay, expected) in [
        (OWNER, false, PackClass::Candidate),
        (Access::Scoped, false, PackClass::Scoped),
        (Access::Import, false, PackClass::Import),
        (Access::NoOwner, false, PackClass::NoOwner),
        (OWNER, true, PackClass::Overlay),
    ] {
        assert_eq!(access.classify(&request, &selection, overlay), expected);
    }
    let native = FetchSelection::Native(Default::default());
    assert_eq!(OWNER.classify(&request, &native, false), PackClass::Native);
}

#[test]
fn both_request_and_selected_plan_can_require_local_generation() {
    for class in [
        PackClass::Negotiating,
        PackClass::Shallow,
        PackClass::Filtered,
        PackClass::ExternalBases,
        PackClass::Empty,
    ] {
        let (mut request, mut plan) = clone_plan();
        match class {
            PackClass::Negotiating => request.done = false,
            PackClass::Shallow => plan.unshallow.push(plan.wants[0]),
            PackClass::Filtered => request.filter = UploadPackFilter::BlobNone,
            PackClass::ExternalBases => plan.common_haves.push(plan.wants[0]),
            PackClass::Empty => plan.object_ids.clear(),
            _ => unreachable!(),
        }
        let selection = FetchSelection::Planned(plan);
        assert_eq!(OWNER.classify(&request, &selection, false), class);
    }
}

#[test]
fn object_count_and_version_pairs_have_independent_bounds() {
    let pairs = (MAX_ID_BYTES / 20 - MAX_OBJECTS) / 2;
    for (objects, versions, class) in [
        (MAX_OBJECTS, pairs, PackClass::Candidate),
        (MAX_OBJECTS, pairs + 1, PackClass::Oversized),
        (MAX_OBJECTS + 1, 0, PackClass::Oversized),
    ] {
        let (request, mut plan) = clone_plan();
        let tip = plan.wants[0];
        plan.object_ids.resize(objects, tip);
        plan.versions.resize(
            versions,
            VersionPair {
                newer: tip,
                older: tip,
            },
        );
        let selection = FetchSelection::Planned(plan);
        assert_eq!(OWNER.classify(&request, &selection, false), class);
    }
}

const BINDING: Binding = Binding {
    repository: Uuid::from_u128(7),
    placement: 4,
    epoch: 19,
    capture: [17; 32],
};

fn selection() -> Selection {
    let newer = ObjectId::from_hex(&[b'a'; 40]).unwrap();
    let older = ObjectId::from_hex(&[b'b'; 40]).unwrap();
    Selection {
        objects: vec![older, newer],
        versions: vec![VersionPair { newer, older }],
    }
}

#[test]
fn a_worker_must_have_the_same_repository_placement_owner_epoch_and_capture() {
    let bytes = selection().encode(BINDING).unwrap();
    let expected = blake3::hash(&bytes);
    for stale in [
        Binding {
            repository: Uuid::from_u128(8),
            ..BINDING
        },
        Binding {
            placement: 5,
            ..BINDING
        },
        Binding {
            epoch: 20,
            ..BINDING
        },
        Binding {
            capture: [18; 32],
            ..BINDING
        },
    ] {
        assert!(Selection::decode(&bytes, expected, stale).is_none());
    }
}

#[test]
fn an_independent_digest_binds_order_membership_and_delta_direction() {
    let mut plan = selection();
    let original = plan.encode(BINDING).unwrap();
    let expected = blake3::hash(&original);
    plan.objects.reverse();
    let reordered = plan.encode(BINDING).unwrap();
    plan.objects.reverse();
    plan.objects.push(ObjectId::from_hex(&[b'c'; 40]).unwrap());
    let extra = plan.encode(BINDING).unwrap();
    plan.objects.pop();
    let pair = &mut plan.versions[0];
    std::mem::swap(&mut pair.newer, &mut pair.older);
    let reversed = plan.encode(BINDING).unwrap();
    for changed in [reordered, extra, reversed] {
        assert!(Selection::decode(&changed, expected, BINDING).is_none());
        assert!(Selection::decode(&changed, blake3::hash(&changed), BINDING).is_some());
    }
}

#[test]
fn malformed_selections_fail_even_with_a_matching_digest() {
    let good = selection().encode(BINDING).unwrap();
    let refused = |bytes: &[u8]| {
        assert!(Selection::decode(bytes, blake3::hash(bytes), BINDING).is_none());
    };
    for end in 0..good.len() {
        refused(&good[..end]);
    }
    refused(&[good.as_slice(), &[0]].concat());
    refused(&vec![0; MAX_ID_BYTES + 1]);
    for (index, value) in [
        (3, 2),
        (36, 255),
        (37, 0),
        (38, 255),
        (39, 0),
        (HEADER + 41, 2),
        (HEADER + 43, 1),
    ] {
        let mut bytes = good.clone();
        bytes[index] = value;
        refused(&bytes);
    }
    let mut bytes = good;
    bytes.copy_within(HEADER..HEADER + 20, HEADER + 20);
    refused(&bytes);
    bytes[HEADER..HEADER + 20].fill(0);
    refused(&bytes);
}

#[test]
fn largest_selection_preserves_exact_object_and_version_order() {
    let objects = (1..=MAX_OBJECTS)
        .map(|i| {
            let mut oid = [0; 20];
            oid[..8].copy_from_slice(&(i as u64).to_be_bytes());
            ObjectId::try_from(oid.as_slice()).unwrap()
        })
        .collect::<Vec<_>>();
    let pairs = (MAX_ID_BYTES / 20 - MAX_OBJECTS) / 2;
    let versions = objects
        .windows(2)
        .take(pairs)
        .map(|pair| VersionPair {
            newer: pair[1],
            older: pair[0],
        })
        .collect();
    let mut plan = Selection { objects, versions };
    let bytes = plan.encode(BINDING).unwrap();
    assert_eq!(bytes.len(), HEADER + 20 * MAX_OBJECTS + 4 * pairs);
    let decoded = Selection::decode(&bytes, blake3::hash(&bytes), BINDING).unwrap();
    assert_eq!(decoded.objects, plan.objects);
    assert_eq!(decoded.versions, plan.versions);
    plan.versions.push(plan.versions[0]);
    assert!(plan.encode(BINDING).is_none());
}

#[tokio::test]
async fn preflight_requires_a_settled_capture_and_self_contained_version_hints() {
    let (_, mut plan) = clone_plan();
    plan.versions = selection().versions;
    let external = FetchSelection::Planned(plan.clone());
    plan.object_ids = selection().objects;
    let complete = FetchSelection::Planned(plan);
    let digest = Some(BINDING.capture);
    for (access, selection, capture, expected) in [
        (OWNER, &complete, digest, Some(HEADER + 44)),
        (OWNER, &complete, None, None),
        (OWNER, &external, digest, None),
        (Access::Scoped, &complete, digest, None),
        (Access::Import, &complete, digest, None),
        (Access::NoOwner, &complete, digest, None),
    ] {
        assert_eq!(
            access
                .preflight(selection, 4, capture, false)
                .await
                .map(|plan| plan.bytes),
            expected
        );
    }
}
