//! Pairing (docs/architecture/identity.md#adding-a-device-pairing): the inviting node hands
//! out single-use links and passes the joining node's request to the client that asked;
//! the joining node dials the link's key and waits for the device list.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hame_identity::{
    Change, Device, DeviceKey, DeviceKind, JoinReply, JoinRequest, Link, Signed, Token, to_text,
};
use hame_proto::control::device::{Invitation, JoinCode};
use hame_proto::rpc::Done;
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_proto::rpc::server::Items;
use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::{RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, TransportAddr};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::devices::DeviceService;

/// The pairing service's ALPN.
pub const PAIR_ALPN: &[u8] = b"hame/pair/1";

/// How long a link stays valid, and how long its request waits for approval.
const LINK_TTL: Duration = Duration::from_secs(10 * 60);

/// How long a joining node gets to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// A pairing message's largest size: a device list of thousands of operations.
const MAX_MESSAGE: u32 = 4 << 20;

#[derive(Debug)]
pub(crate) struct Pairing {
    endpoint: Endpoint,
    devices: Arc<DeviceService>,
    /// Addresses learned from pairing, which the endpoint looks keys up in.
    known: MemoryLookup,
    /// Open links, by their token's hash.
    links: Mutex<HashMap<[u8; 32], Open>>,
    /// Requests shown to a client and waiting for `pair.approve`, by id.
    waiting: Mutex<HashMap<String, Waiting>>,
}

#[derive(Debug)]
struct Open {
    expires: Instant,
    arrived: mpsc::Sender<Arrival>,
}

#[derive(Debug)]
struct Arrival {
    device: Device,
    reply: oneshot::Sender<JoinReply>,
}

#[derive(Debug)]
struct Waiting {
    device: Device,
    reply: oneshot::Sender<JoinReply>,
    joined: oneshot::Sender<()>,
}

impl Pairing {
    pub(crate) fn new(
        endpoint: Endpoint,
        devices: Arc<DeviceService>,
        known: MemoryLookup,
    ) -> Self {
        Self {
            endpoint,
            devices,
            known,
            links: Mutex::default(),
            waiting: Mutex::default(),
        }
    }

    /// Hands out a link, passes on the request that uses it, and answers once the device
    /// has joined.
    pub(crate) async fn invite(&self, items: &mut Items<Invitation>) -> Result<Done, ErrorBody> {
        let heads = self
            .devices
            .heads()
            .await
            .ok_or_else(|| invalid("start a network first"))?;
        let link = Link {
            node: self.endpoint.id(),
            token: Token::generate(),
            addrs: self.endpoint.addr().ip_addrs().copied().collect(),
        };
        let expires = Instant::now() + LINK_TTL;
        let (arrived, mut arrivals) = mpsc::channel(1);
        let hash = link.token.hash();
        self.links
            .lock()
            .expect("links poisoned")
            .insert(hash, Open { expires, arrived });

        items
            .send(&Invitation::Link {
                link: link.to_string(),
            })
            .await;
        let arrival = tokio::select! {
            arrival = arrivals.recv() => arrival,
            () = tokio::time::sleep_until(expires) => None,
            error = items.cancelled() => {
                self.links.lock().expect("links poisoned").remove(&hash);
                return Err(error);
            }
        };
        self.links.lock().expect("links poisoned").remove(&hash);
        let Some(Arrival { device, reply }) = arrival else {
            return Err(invalid("the link expired unused"));
        };

        let id = to_text(&hash);
        let request = Invitation::Request {
            id: id.clone(),
            code: link.code(device.key),
            device: to_text(&device),
            parents: to_text(&heads),
        };
        let (joined, approved) = oneshot::channel();
        self.waiting.lock().expect("waiting poisoned").insert(
            id.clone(),
            Waiting {
                device,
                reply,
                joined,
            },
        );
        items.send(&request).await;
        let outcome = tokio::select! {
            approved = approved => approved.map_err(|_| invalid("the approval failed")),
            () = tokio::time::sleep_until(expires) => Err(invalid("nobody approved in time")),
            error = items.cancelled() => Err(error),
        };
        if let Some(waiting) = self.waiting.lock().expect("waiting poisoned").remove(&id) {
            let _ = waiting.reply.send(JoinReply::Refused("declined".into()));
        }
        outcome?;

        Ok(Done {})
    }

    /// Adds the device a request named, with the add a client signed.
    pub(crate) async fn approve(&self, id: &str, op: Signed) -> Result<(), ErrorBody> {
        let waiting = self
            .waiting
            .lock()
            .expect("waiting poisoned")
            .remove(id)
            .ok_or_else(|| ErrorBody::new(ErrorCode::NotFound, "no such pairing request"))?;
        if op.operation.change != Change::Add(waiting.device.clone()) {
            let _ = waiting
                .reply
                .send(JoinReply::Refused("approval failed".into()));
            return Err(invalid("the signed add isn't the requesting device's"));
        }

        let ops = match self.devices.change(op).await {
            Ok(ops) => ops,
            Err(error) => {
                let _ = waiting
                    .reply
                    .send(JoinReply::Refused("approval failed".into()));
                return Err(error);
            }
        };
        let _ = waiting.reply.send(JoinReply::Joined(ops));
        let _ = waiting.joined.send(());

        Ok(())
    }

    /// Answers a joining node's connection: its request, then the device list or a refusal.
    pub(crate) async fn answer(&self, peer: DeviceKey, mut send: SendStream, mut recv: RecvStream) {
        let reply = match tokio::time::timeout(REQUEST_TIMEOUT, read(&mut recv)).await {
            Ok(Ok(request)) => self.request(peer, request).await,
            _ => return,
        };
        if write(&mut send, &reply).await.is_ok() {
            let _ = send.finish();
            let _ = send.stopped().await;
        }
    }

    async fn request(&self, peer: DeviceKey, request: JoinRequest) -> JoinReply {
        let open = self
            .links
            .lock()
            .expect("links poisoned")
            .remove(&request.token.hash());
        let Some(open) = open.filter(|open| open.expires > Instant::now()) else {
            return JoinReply::Refused("this link was already used or has expired".into());
        };
        self.known.add_endpoint_info(address(peer, &request.addrs));
        let device = Device {
            key: peer,
            name: request.name,
            kind: DeviceKind::Node,
            admin: request.admin,
        };
        let (reply, answer) = oneshot::channel();
        if open.arrived.try_send(Arrival { device, reply }).is_err() {
            return JoinReply::Refused("the invitation was closed".into());
        }

        answer
            .await
            .unwrap_or_else(|_| JoinReply::Refused("the invitation was closed".into()))
    }

    /// Joins the network `link` invites to, as `name`, with `admin` if it should be one.
    pub(crate) async fn join(
        &self,
        link: Link,
        name: String,
        admin: Option<hame_identity::AdminKey>,
        items: &mut Items<JoinCode>,
    ) -> Result<Done, ErrorBody> {
        let unavailable = |e: String| ErrorBody::new(ErrorCode::Unavailable, e);
        if self.devices.heads().await.is_some() {
            return Err(invalid("this machine already belongs to a network"));
        }
        let request = JoinRequest {
            token: link.token,
            name,
            admin,
            addrs: self.endpoint.addr().ip_addrs().copied().collect(),
        };
        self.known
            .add_endpoint_info(address(link.node, &link.addrs));
        let connection = self
            .endpoint
            .connect(link.node, PAIR_ALPN)
            .await
            .map_err(|e| unavailable(format!("reaching the inviting node: {e}")))?;
        let (mut send, mut recv) = connection
            .open_bi()
            .await
            .map_err(|e| unavailable(e.to_string()))?;

        write(&mut send, &request)
            .await
            .map_err(|e| unavailable(e.to_string()))?;
        items
            .send(&JoinCode {
                code: link.code(self.endpoint.id()),
            })
            .await;
        let reply = tokio::select! {
            reply = read::<JoinReply>(&mut recv) => reply.map_err(|e| unavailable(e.to_string()))?,
            error = items.cancelled() => return Err(error),
        };

        match reply {
            JoinReply::Joined(ops) => self.devices.join(ops).await.map(|_| Done {}),
            JoinReply::Refused(reason) => Err(ErrorBody::new(ErrorCode::Forbidden, reason)),
        }
    }
}

fn address(key: DeviceKey, addrs: &[std::net::SocketAddr]) -> EndpointAddr {
    EndpointAddr::from_parts(key, addrs.iter().copied().map(TransportAddr::Ip))
}

/// Reads one length-prefixed postcard message.
async fn read<T: DeserializeOwned>(recv: &mut RecvStream) -> std::io::Result<T> {
    let len = recv.read_u32().await?;
    if len > MAX_MESSAGE {
        return Err(std::io::Error::other("pairing message too large"));
    }
    let mut bytes = vec![0; len as usize];
    AsyncReadExt::read_exact(recv, &mut bytes).await?;

    postcard::from_bytes(&bytes).map_err(std::io::Error::other)
}

async fn write<T: Serialize>(send: &mut SendStream, message: &T) -> std::io::Result<()> {
    let bytes = postcard::to_stdvec(message).map_err(std::io::Error::other)?;
    send.write_u32(bytes.len() as u32).await?;
    AsyncWriteExt::write_all(send, &bytes).await
}

fn invalid(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidParams, message)
}
