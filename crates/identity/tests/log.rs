//! The device list's rules, through `Log`.

use std::collections::BTreeSet;

use hame_identity::{
    AdminSigner, Change, Device, DeviceKind, DeviceSecret, Log, LogError, OpId, Operation,
    SoftwareKey,
};

/// A device with its own admin key.
struct Admin {
    device: Device,
    key: SoftwareKey,
}

fn admin(name: &str) -> Admin {
    let key = SoftwareKey::generate();
    let device = Device {
        key: DeviceSecret::generate().public(),
        name: name.into(),
        kind: DeviceKind::Node,
        admin: Some(key.key()),
    };

    Admin { device, key }
}

fn server(name: &str) -> Device {
    Device {
        key: DeviceSecret::generate().public(),
        name: name.into(),
        kind: DeviceKind::Node,
        admin: None,
    }
}

fn op(by: &Admin, parents: &[OpId], change: Change) -> hame_identity::Signed {
    Operation {
        parents: parents.iter().copied().collect(),
        change,
        signer: by.key.key(),
    }
    .sign(&by.key)
    .unwrap()
}

/// A log started by `first`, and the genesis's id.
fn started(first: &Admin) -> (Log, OpId) {
    let genesis = op(first, &[], Change::Genesis(first.device.clone()));
    let id = genesis.id();

    (Log::new(genesis).unwrap(), id)
}

fn names(log: &Log) -> BTreeSet<String> {
    log.devices().iter().map(|d| d.name.clone()).collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| n.to_string()).collect()
}

#[test]
fn an_operation_signed_by_a_device_that_isnt_an_admin_is_refused() {
    let mac = admin("mac");
    let outsider = admin("outsider");
    let (mut log, genesis) = started(&mac);

    let result = log.insert(op(&outsider, &[genesis], Change::Add(server("theirs"))));

    assert_eq!(result, Err(LogError::NotAnAdmin));
    assert_eq!(names(&log), set(&["mac"]));
}

#[test]
fn an_operation_whose_signature_was_tampered_with_is_refused() {
    let mac = admin("mac");
    let (mut log, genesis) = started(&mac);
    let mut signed = op(&mac, &[genesis], Change::Add(server("box")));

    signed.operation.change = Change::Add(server("attacker"));

    assert_eq!(log.insert(signed), Err(LogError::BadSignature));
}

#[test]
fn concurrent_adds_by_two_admins_both_count() {
    let (mac, pc) = (admin("mac"), admin("pc"));
    let (mut log, genesis) = started(&mac);
    let added_pc = log
        .insert(op(&mac, &[genesis], Change::Add(pc.device.clone())))
        .unwrap();

    log.insert(op(&mac, &[added_pc], Change::Add(server("box"))))
        .unwrap();
    log.insert(op(&pc, &[added_pc], Change::Add(server("pi"))))
        .unwrap();

    assert_eq!(names(&log), set(&["mac", "pc", "box", "pi"]));
    assert_eq!(log.heads().len(), 2);
}

#[test]
fn a_revoked_admin_cant_add_a_device_by_pretending_it_hadnt_seen_its_revocation() {
    let (mac, stolen) = (admin("mac"), admin("stolen"));
    let (mut log, genesis) = started(&mac);
    let added = log
        .insert(op(&mac, &[genesis], Change::Add(stolen.device.clone())))
        .unwrap();
    log.insert(op(&mac, &[added], Change::Revoke(stolen.device.key)))
        .unwrap();

    log.insert(op(&stolen, &[added], Change::Add(server("attacker"))))
        .unwrap();

    assert_eq!(names(&log), set(&["mac"]));
}

#[test]
fn devices_an_admin_added_before_its_revocation_stay() {
    let (mac, stolen) = (admin("mac"), admin("stolen"));
    let (mut log, genesis) = started(&mac);
    let added = log
        .insert(op(&mac, &[genesis], Change::Add(stolen.device.clone())))
        .unwrap();
    let added_box = log
        .insert(op(&stolen, &[added], Change::Add(server("box"))))
        .unwrap();

    log.insert(op(&mac, &[added_box], Change::Revoke(stolen.device.key)))
        .unwrap();

    assert_eq!(names(&log), set(&["mac", "box"]));
}

#[test]
fn an_admin_revoked_before_it_signs_counts_for_nothing_afterwards() {
    let (mac, pc) = (admin("mac"), admin("pc"));
    let (mut log, genesis) = started(&mac);
    let added = log
        .insert(op(&mac, &[genesis], Change::Add(pc.device.clone())))
        .unwrap();
    let revoked = log
        .insert(op(&mac, &[added], Change::Revoke(pc.device.key)))
        .unwrap();

    log.insert(op(&pc, &[revoked], Change::Revoke(mac.device.key)))
        .unwrap();

    assert_eq!(names(&log), set(&["mac"]));
}

#[test]
fn two_admins_that_revoke_each_other_are_both_out() {
    let (mac, pc, phone) = (admin("mac"), admin("pc"), admin("phone"));
    let (mut log, genesis) = started(&mac);
    let added_pc = log
        .insert(op(&mac, &[genesis], Change::Add(pc.device.clone())))
        .unwrap();
    let added_phone = log
        .insert(op(&mac, &[added_pc], Change::Add(phone.device.clone())))
        .unwrap();

    log.insert(op(&pc, &[added_phone], Change::Revoke(phone.device.key)))
        .unwrap();
    log.insert(op(&phone, &[added_phone], Change::Revoke(pc.device.key)))
        .unwrap();

    assert_eq!(names(&log), set(&["mac"]));
}

#[test]
fn a_second_genesis_is_refused() {
    let (mac, other) = (admin("mac"), admin("other"));
    let (mut log, genesis) = started(&mac);

    let result = log.insert(op(&mac, &[genesis], Change::Genesis(other.device.clone())));

    assert_eq!(result, Err(LogError::BadGenesis));
}

#[test]
fn every_node_reaches_the_same_devices_whatever_order_operations_arrive_in() {
    let (mac, pc, phone) = (admin("mac"), admin("pc"), admin("phone"));
    let (mut log, genesis) = started(&mac);
    let ops = {
        let added_pc = op(&mac, &[genesis], Change::Add(pc.device.clone()));
        let added_phone = op(&mac, &[added_pc.id()], Change::Add(phone.device.clone()));
        let by_pc = op(&pc, &[added_phone.id()], Change::Revoke(phone.device.key));
        let by_phone = op(&phone, &[added_phone.id()], Change::Add(server("box")));
        [added_pc, added_phone, by_phone, by_pc]
    };
    let mut other = log.clone();

    for signed in ops.iter() {
        log.insert(signed.clone()).unwrap();
    }
    for signed in [&ops[0], &ops[1], &ops[3], &ops[2]] {
        other.insert(signed.clone()).unwrap();
    }

    assert_eq!(names(&log), names(&other));
    assert_eq!(names(&log), set(&["mac", "pc"]));
}
