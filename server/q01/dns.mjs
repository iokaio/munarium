// SPDX-License-Identifier: Apache-2.0
// An IPv4-only fixture with an issuer that has a large, unreachable AAAA set.
import { createSocket } from "node:dgram";
import { lookup } from "node:dns/promises";
import { createServer } from "node:net";

const issuer = "issuer.q01.test";

async function answer(query, tcp) {
  const labels = [];
  let end = 12;
  while (end < query.length && query[end] > 0 && query[end] <= 63) {
    const length = query[end++];
    labels.push(query.toString("ascii", end, end + length));
    end += length;
  }
  if (end + 5 > query.length || query[end] !== 0) return;
  const type = query.readUInt16BE(end + 1);
  const matches = labels.join(".").toLowerCase() === issuer && (type === 1 || type === 28);
  const header = Buffer.alloc(12);
  query.copy(header, 0, 0, 2);
  header.writeUInt16BE(matches ? (tcp ? 0x8180 : 0x8380) : 0x8183, 2);
  header.writeUInt16BE(1, 4);
  const records = [];
  if (matches && tcp) {
    if (type === 1) {
      const { address } = await lookup("issuer", { family: 4 });
      records.push(Buffer.from(address.split(".").map(Number)));
    } else {
      for (let i = 1; i <= 64; i++) {
        // 2001:db8::/32 is reserved for documentation and unroutable here.
        const address = Buffer.alloc(16);
        address.writeUInt32BE(0x20010db8);
        address.writeUInt16BE(i, 14);
        records.push(address);
      }
    }
  }
  header.writeUInt16BE(records.length, 6);
  return Buffer.concat([header, query.subarray(12, end + 5), ...records.map((address) => {
    const record = Buffer.alloc(12);
    record.writeUInt16BE(0xc00c);
    record.writeUInt16BE(type, 2);
    record.writeUInt16BE(1, 4);
    record.writeUInt32BE(30, 6);
    record.writeUInt16BE(address.length, 10);
    return Buffer.concat([record, address]);
  })]);
}

const udp = createSocket("udp4");
udp.on("message", async (packet, peer) => {
  const reply = await answer(packet, false).catch(() => undefined);
  if (reply) udp.send(reply, peer.port, peer.address);
});
udp.bind(53, "0.0.0.0");
createServer((socket) => {
  socket.on("error", () => socket.destroy());
  socket.setTimeout(5000, () => socket.destroy());
  let input = Buffer.alloc(0);
  socket.on("data", (chunk) => {
    input = Buffer.concat([input, chunk]);
    while (input.length >= 2 && input.length >= input.readUInt16BE() + 2) {
      const end = input.readUInt16BE() + 2;
      answer(input.subarray(2, end), true).then((reply) => {
        if (!reply || socket.destroyed) return;
        const length = Buffer.alloc(2);
        length.writeUInt16BE(reply.length);
        socket.write(Buffer.concat([length, reply]));
      }, () => socket.destroy());
      input = input.subarray(end);
    }
  });
}).listen(53, "0.0.0.0");
