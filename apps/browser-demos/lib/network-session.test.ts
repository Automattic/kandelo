import assert from "node:assert/strict";
import test from "node:test";
import { encodeSessionInvitation } from "../../../web-libs/kandelo-session/src/session-invitation";

import type { RemoteSessionSnapshot } from "../../../host/src/networking/session-links.ts";
import type { PeerConnection } from "../../../web-libs/kandelo-session/src/peer-connection.ts";
import * as realSignalling from "./peer-signalling.ts";
import {
  NetworkSessionController, SESSION_MEMBER_CAP, sessionInvitation, sessionLink,
  type SessionComputer, type SessionSignalling, type SessionTransport,
} from "./network-session.ts";

const SERVER = "https://signal.test/piplet.php";
test("activity invitations carry typed offers while ordinary room links drop startup fragments", () => {
  const offer = { version: 1 as const, package: "termchat", packageVersion: "1.3.1", manifestSha256: "a".repeat(64), offer: "chat", values: { name: "alice" } };
  const url = new URL(sessionLink("https://kandelo.test/?profile=shell#k1=script", "abcdefghijklmnopqrstuvwxyz", "Chat"));
  assert.equal(url.hash, "");
  url.hash = encodeSessionInvitation(offer);
  assert.deepEqual(sessionInvitation(url.href)?.offer, offer);
  url.searchParams.delete("network");
  assert.throws(() => sessionInvitation(url.href), /requires a valid network room/);
  assert.throws(() => sessionInvitation("https://kandelo.test/?network=abcdefghijklmnopqrstuvwxyz#ks2=eA"), /Unsupported/);
});
const until = async (check: () => boolean, what: string) => {
  const deadline = Date.now() + 2000;
  while (!check()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
};

/** The room API's semantics over an in-memory store, as piplet keeps them. */
function fakeSignalling() {
  const rooms = new Map<string, { key: string; name: string; joins: Map<string, { offer: string; answer: string | null; refused: string | null }> }>();
  const api: SessionSignalling = {
    ...realSignalling,
    async hostRoom(_server, room, key, name) {
      const existing = rooms.get(room);
      if (existing && existing.key !== key) throw new Error("forbidden");
      const entry = existing ?? { key, name, joins: new Map() };
      rooms.set(room, entry);
      const joins = [...entry.joins].filter(([, j]) => j.answer === null && j.refused === null).map(([join, j]) => ({ join, offer: j.offer }));
      return { room, name: entry.name, joins };
    },
    async answerRoomJoin(_server, room, _key, join, answer) { rooms.get(room)!.joins.get(join)!.answer = answer; },
    async refuseRoomJoin(_server, room, _key, join, reason) { rooms.get(room)!.joins.get(join)!.refused = reason; },
    async closeRoom(_server, room) { rooms.delete(room); },
    async readRoom(_server, room) {
      const entry = rooms.get(room);
      if (!entry) throw new realSignalling.RoomClosedError("no such room");
      return { room, name: entry.name };
    },
    async postRoomJoin(_server, room, join, offer) {
      const entry = rooms.get(room);
      if (!entry) throw new realSignalling.RoomClosedError("no such room");
      entry.joins.set(join, { offer, answer: null, refused: null });
    },
    async waitForRoomAnswer(_server, room, join, stillWanted) {
      while (stillWanted()) {
        const status = rooms.get(room)?.joins.get(join);
        if (!status) throw new Error("the room closed");
        if (status.refused !== null) throw new Error(`the hosting computer refused: ${status.refused}`);
        if (status.answer !== null) return status.answer;
        await new Promise((resolve) => setTimeout(resolve, 5));
      }
      return null;
    },
  };
  return { api, rooms };
}

function fakeLink(): PeerConnection & { closed: boolean } {
  const listeners = new Set<() => void>();
  const link = {
    channels: new Map(), messages: new Map(), maxMessageSize: 65536, closed: false,
    onClose(listener: () => void) { listeners.add(listener); return () => listeners.delete(listener); },
    onFailure() { return () => {}; },
    close() { if (link.closed) return; link.closed = true; for (const listener of listeners) listener(); },
  };
  return link as unknown as PeerConnection & { closed: boolean };
}

/** Offers and answers pair links through a shared table, like real WebRTC. */
function fakeTransport(pairs: Map<string, PeerConnection>): SessionTransport {
  let next = 0;
  return {
    async createInvite() {
      const invite = `offer-${next++}`;
      return {
        invite,
        async acceptAnswer(answer) { assert.equal(answer, `answer-for-${invite}`); return fakeLink(); },
        cancel() {},
      };
    },
    async answerInvite(code) {
      const link = fakeLink();
      pairs.set(code, link);
      return { answer: `answer-for-${code}`, connected: Promise.resolve(link), cancel() {} };
    },
    bridge(link) {
      const peer = { port: {} as MessagePort, maxPayload: 1200, maxControlBytes: 65536 };
      return { peer, close() { link.close(); } };
    },
  };
}

function fakeComputer(): SessionComputer & { attached: number; joined: number; left: number; state: RemoteSessionSnapshot["state"]; lastDisconnect: string | null } {
  const computer = {
    attached: 0, joined: 0, left: 0, state: "offline" as RemoteSessionSnapshot["state"], lastDisconnect: null as string | null,
    async hostRemoteNetwork() { computer.state = "hosting"; return "10.89.0.1"; },
    async joinRemoteNetwork() { computer.joined++; computer.state = "joined"; return `10.89.0.${computer.joined + 1}`; },
    async attachRemotePeer() { computer.attached++; return computer.attached; },
    async leaveRemoteNetwork() { computer.left++; computer.state = "offline"; },
    async remoteNetworkSnapshot(): Promise<RemoteSessionSnapshot> {
      const members = computer.state === "offline" ? [] : Array.from({ length: computer.attached + 1 }, (_, i) => ({ id: i, address: `10.89.0.${i + 1}`, hostname: i ? `peer-${i}` : "host" }));
      return { state: computer.state, lastDisconnect: computer.lastDisconnect, members } as unknown as RemoteSessionSnapshot;
    },
  };
  return computer;
}

function controller(computer: SessionComputer | null, api: SessionSignalling, pairs = new Map<string, PeerConnection>()) {
  return new NetworkSessionController({
    computer: () => computer, server: () => SERVER, transport: fakeTransport(pairs),
    pageHref: () => "https://kandelo.test/app/?vfs=https://evil.test/x.vfs#boot", api,
    hostPollMs: 5, snapshotPollMs: 5,
  });
}

test("a shared link names the computer and the session, never scripts or other state", () => {
  const link = sessionLink("https://kandelo.test/app/?vfs=https://images.test/doom.kandelo-disk&profile=doom&debug=1#k1=script", "abcdefghijklmnopqrstuvwxyz", "LAN party");
  assert.equal(link, "https://kandelo.test/app/?vfs=https%3A%2F%2Fimages.test%2Fdoom.kandelo-disk&profile=doom&network=abcdefghijklmnopqrstuvwxyz&networkName=LAN+party");
  // A page that runs the default computer names none.
  assert.equal(sessionLink("https://kandelo.test/app/", "abcdefghijklmnopqrstuvwxyz", "LAN party"),
    "https://kandelo.test/app/?network=abcdefghijklmnopqrstuvwxyz&networkName=LAN+party");
  assert.deepEqual(sessionInvitation(link), { room: "abcdefghijklmnopqrstuvwxyz", name: "LAN party" });
  assert.equal(sessionInvitation("https://kandelo.test/app/?network=SHORT"), null);
  assert.equal(sessionInvitation("https://kandelo.test/app/?network=abcdefghijklmnopqrstuvwxyz&networkName=a%00b")?.name, "ab");
});

test("a host admits several joiners through one room", async () => {
  const { api, rooms } = fakeSignalling();
  const hostComputer = fakeComputer();
  const host = controller(hostComputer, api);
  await host.create("  LAN party  ");
  const state = host.getState();
  assert.equal(state.phase, "connected");
  assert.equal(state.name, "LAN party");
  const invitation = sessionInvitation(state.link!)!;
  assert.equal(invitation.name, "LAN party");
  assert.ok(rooms.has(invitation.room));

  const joiners = [fakeComputer(), fakeComputer(), fakeComputer()];
  const controllers = joiners.map((computer) => controller(computer, api));
  await Promise.all(controllers.map((joiner) => joiner.join(invitation.room, invitation.name)));
  for (const joiner of controllers) assert.equal(joiner.getState().phase, "connected", joiner.getState().error ?? "");
  await until(() => hostComputer.attached === 3, "the host to attach three joiners");
  await until(() => host.getState().snapshot?.members.length === 4, "the host snapshot");

  await host.leave();
  assert.equal(rooms.has(invitation.room), false, "leaving closes the room");
  assert.equal(hostComputer.left, 1);
  assert.equal(host.getState().phase, "offline");
  for (const joiner of controllers) await joiner.leave();
});

test("a joiner reports the session ending under it", async () => {
  const { api } = fakeSignalling();
  const host = controller(fakeComputer(), api);
  await host.create("Quake");
  const { room, name } = sessionInvitation(host.getState().link!)!;
  const joinerComputer = fakeComputer();
  const joiner = controller(joinerComputer, api);
  await joiner.join(room, name);
  joinerComputer.state = "offline";
  joinerComputer.lastDisconnect = "the hosting computer closed the session";
  await until(() => joiner.getState().phase === "error", "the joiner to notice");
  // It cannot tell the host leaving from the link failing, and says so; the
  // worker's own reason stays available as detail.
  assert.match(joiner.getState().error!, /The host left, or the link between you failed/);
  assert.equal(joiner.getState().errorDetail, "the hosting computer closed the session");
  assert.equal(joiner.getState().roomClosed, true, "the host's room closes with the session");
  await joiner.leave();
  assert.equal(joiner.getState().roomClosed, false);
  await host.leave();
});

test("a full session refuses the next computer truthfully", async () => {
  const { api } = fakeSignalling();
  const hostComputer = fakeComputer();
  hostComputer.attached = SESSION_MEMBER_CAP - 1;
  const host = controller(hostComputer, api);
  await host.create("Full");
  await until(() => host.getState().snapshot?.members.length === SESSION_MEMBER_CAP, "the full snapshot");
  const { room, name } = sessionInvitation(host.getState().link!)!;
  const joiner = controller(fakeComputer(), api);
  await joiner.join(room, name);
  assert.equal(joiner.getState().phase, "error");
  assert.match(joiner.getState().error!, /session is full/);
  assert.equal(joiner.getState().roomClosed, false, "a full room may have space later");
  await host.leave();
});

test("joining a room that does not exist fails without touching the computer", async () => {
  const { api } = fakeSignalling();
  const computer = fakeComputer();
  const joiner = controller(computer, api);
  await joiner.join("abcdefghijklmnopqrstuvwxyz", "Gone");
  assert.equal(joiner.getState().phase, "error");
  assert.match(joiner.getState().error!, /no such room/);
  assert.equal(joiner.getState().roomClosed, true, "a missing room's invitation is spent");
  assert.equal(computer.joined, 0);
});

test("no computer means no session", async () => {
  const { api } = fakeSignalling();
  const host = controller(null, api);
  await host.create("Nothing");
  assert.equal(host.getState().phase, "error");
  assert.match(host.getState().error!, /Start a computer/);
});
