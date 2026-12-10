//! Your devices: starting a network and pairing, through the daemon's calls, between real
//! daemons on iroh's local network mode.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{Home, next};
use hame_client::Client;
use hame_identity::{
    AdminSigner, Change, Device, DeviceKind, OpId, Operation, SoftwareKey, from_text, to_text,
};
use hame_proto::control::device::{
    DeviceStatus, Devices, Invitation, NetworkCreate, NetworkJoin, PairApprove, PairInvite,
};
use hame_proto::rpc::client::Error;
use hame_proto::rpc::message::ErrorCode;

#[tokio::test]
async fn a_link_adds_the_device_that_uses_it_and_refuses_a_second_use() {
    let (inviter, joiner, latecomer) = (Home::new(), Home::new(), Home::new());
    let admin = SoftwareKey::generate();
    let inviting = inviter.client().await;
    start_network(&inviting, &admin).await;
    let (joining, late) = (joiner.client().await, latecomer.client().await);

    let mut invitation = inviting.stream(PairInvite {}).await.unwrap();
    let Invitation::Link { link } = next(&mut invitation).await else {
        panic!("the invitation starts with the link");
    };
    let mut join = joining.stream(join_with(&link)).await.unwrap();
    let joiner_code = next(&mut join).await.code;
    let Invitation::Request {
        id,
        code,
        device,
        parents,
    } = next(&mut invitation).await
    else {
        panic!("a request follows the link");
    };
    let device: Device = from_text(&device, "device").unwrap();
    let parents: BTreeSet<OpId> = from_text(&parents, "parents").unwrap();
    let add = Operation {
        parents,
        change: Change::Add(device),
        signer: admin.key(),
    }
    .sign(&admin)
    .unwrap();
    inviting
        .call(PairApprove {
            id,
            operation: to_text(&add),
        })
        .await
        .unwrap();
    let joined = ended(join.next()).await;
    let mut second = late.stream(join_with(&link)).await.unwrap();
    next(&mut second).await;
    let refused = ended(second.next()).await;

    assert_eq!(code, joiner_code);
    assert!(joined.is_none(), "the join failed: {joined:?}");
    let (on_inviter, on_joiner) = (devices(&inviting).await, devices(&joining).await);
    assert_eq!(on_inviter.user, on_joiner.user);
    assert_eq!(names(&on_inviter), names(&on_joiner));
    assert_eq!(on_joiner.devices.len(), 2);
    assert!(
        matches!(
            &refused,
            Some(Err(Error::Remote(e))) if e.code == ErrorCode::Forbidden
        ),
        "a second use wasn't refused: {refused:?}"
    );
}

async fn start_network(client: &Client, admin: &SoftwareKey) {
    let status = devices(client).await;
    let genesis = Operation {
        parents: BTreeSet::new(),
        change: Change::Genesis(Device {
            key: status.key.parse().unwrap(),
            name: "inviter".into(),
            kind: DeviceKind::Node,
            admin: Some(admin.key()),
        }),
        signer: admin.key(),
    }
    .sign(admin)
    .unwrap();

    client
        .call(NetworkCreate {
            genesis: to_text(&genesis),
        })
        .await
        .unwrap();
}

fn join_with(link: &str) -> NetworkJoin {
    NetworkJoin {
        link: link.into(),
        name: "joiner".into(),
        admin: None,
    }
}

async fn devices(client: &Client) -> Devices {
    client.call(DeviceStatus {}).await.unwrap()
}

fn names(devices: &Devices) -> BTreeSet<String> {
    devices.devices.iter().map(|d| d.name.clone()).collect()
}

/// What a stream's last `next` gives, failing the test if it takes over 10 seconds.
async fn ended<T>(last: impl Future<Output = Option<T>>) -> Option<T> {
    tokio::time::timeout(Duration::from_secs(10), last)
        .await
        .expect("the stream stalled")
}
