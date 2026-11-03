// A provider that is not ours: Node's standard library and the protocol, no SDK.
// Line JSON on a Unix socket, one request per line:
//   {"id":1,"op":"call","method":"list","args":{...}}  -> {"id":1,"result":...} or {"id":1,"error":"..."}
//   {"id":2,"op":"subscribe","path":"notebooks"}       -> {"id":2,"event":...}, now and on every change
//   {"id":3,"op":"unsubscribe","sub":2}                -> {"id":3,"result":null}
//   {"id":4,"op":"get","path":"notebooks"}             -> {"id":4,"result":...}
//
// It asks nobody about permissions: the gate does that before a call gets here
// (tessela.toml says which). `wipe` is deliberately in no permission, so no guest
// can ever reach it. What it does check is what only it can know: a notebook
// name has to be one it would create.

import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";

const socket = join(process.env.TESSELA_SERVICES_DIR, "notes.sock");
const data = process.env.TESSELA_DATA_DIR;
const MAX_LINE = 1 << 20;
const MAX_TEXT = 1 << 16;

const file = (notebook) => {
  if (typeof notebook !== "string" || !/^[a-z0-9-]{1,40}$/.test(notebook)) throw new Error(`not a notebook: ${notebook}`);
  return join(data, `${notebook}.json`);
};

const read = (notebook) => {
  const path = file(notebook);
  return existsSync(path) ? JSON.parse(readFileSync(path, "utf8")) : [];
};

const write = (notebook, notes) => {
  const path = file(notebook);
  writeFileSync(`${path}.new`, JSON.stringify(notes));
  renameSync(`${path}.new`, path);
  changed();
};

const notebooks = () =>
  readdirSync(data)
    .filter((f) => f.endsWith(".json"))
    .map((f) => f.slice(0, -".json".length))
    .sort();

const methods = {
  list: ({ notebook }) => read(notebook),
  add: ({ notebook, text }) => {
    if (typeof text !== "string" || !text.trim() || text.length > MAX_TEXT) throw new Error("a note is some text");
    const note = { id: Date.now(), text: text.trim() };
    write(notebook, [...read(notebook), note]);
    return note;
  },
  remove: ({ notebook, id }) => {
    write(notebook, read(notebook).filter((n) => n.id !== id));
    return null;
  },
  wipe: () => {
    for (const name of notebooks()) rmSync(file(name));
    changed();
    return null;
  },
};

const subscribers = new Set();
const changed = () => {
  for (const { send, id } of subscribers) send({ id, event: notebooks() });
};

function handle(request, send, own) {
  const { id, op } = request;
  switch (op) {
    case "call": {
      // On stderr, which the runner keeps: what really got here, and nothing else does.
      console.error(`call ${request.method} ${JSON.stringify(request.args)}`);
      const method = Object.hasOwn(methods, request.method) && methods[request.method];
      if (!method) return send({ id, error: `no method ${request.method}` });
      try {
        send({ id, result: method(request.args ?? {}) ?? null });
      } catch (e) {
        send({ id, error: e.message });
      }
      return;
    }
    case "subscribe": {
      console.error(`subscribe ${request.path}`);
      if (request.path !== "notebooks") return send({ id, error: `no topic ${request.path}` });
      const sub = { send, id };
      subscribers.add(sub);
      own.set(id, sub);
      return send({ id, event: notebooks() });
    }
    case "unsubscribe":
      subscribers.delete(own.get(request.sub));
      own.delete(request.sub);
      return send({ id, result: null });
    case "get":
      if (request.path !== "notebooks") return send({ id, error: `no topic ${request.path}` });
      return send({ id, result: notebooks() });
    case "describe":
      return send({ id, result: { name: "notes", paths: ["notebooks"], methods: Object.keys(methods) } });
    default:
      return send({ id, error: `no op ${op}` });
  }
}

const server = createServer((conn) => {
  const send = (message) => conn.writable && conn.write(`${JSON.stringify(message)}\n`);
  const own = new Map();
  let buffer = "";
  conn.setEncoding("utf8");
  conn.on("data", (chunk) => {
    buffer += chunk;
    if (buffer.length > MAX_LINE) return conn.destroy();
    let end;
    while ((end = buffer.indexOf("\n")) >= 0) {
      const line = buffer.slice(0, end);
      buffer = buffer.slice(end + 1);
      try {
        handle(JSON.parse(line), send, own);
      } catch {
        return conn.destroy();
      }
    }
  });
  const gone = () => own.forEach((sub) => subscribers.delete(sub));
  conn.on("close", gone);
  conn.on("error", gone);
});

mkdirSync(data, { recursive: true });
if (existsSync(socket)) unlinkSync(socket);
const stop = () => {
  server.close();
  process.exit(0);
};
process.on("SIGTERM", stop);
process.on("SIGINT", stop);
server.listen(socket, () => console.error(`notes on ${socket}`));

// Linux would stop us with the runner; macOS has no such thing.
const parent = process.ppid;
setInterval(() => process.ppid !== parent && stop(), 1000).unref();
