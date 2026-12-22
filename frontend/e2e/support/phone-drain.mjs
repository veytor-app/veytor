#!/usr/bin/env node
import { createConnection } from "node:net";
import { join } from "node:path";

process.exitCode = 1;
if (process.argv.length === 2 && process.env.VEYTOR_E2E_PHONE_DIR) {
  const socket = createConnection(join(process.env.VEYTOR_E2E_PHONE_DIR, "drain.sock"));
  const deadline = setTimeout(() => socket.destroy(), 30_000);
  let reply = "";
  socket.setEncoding("utf8");
  socket.on("data", (part) => {
    reply += part;
  });
  socket.on("error", () => socket.destroy());
  socket.on("close", (failed) => {
    clearTimeout(deadline);
    if (!failed && socket.readableEnded && reply === "ok") process.exitCode = 0;
  });
}
