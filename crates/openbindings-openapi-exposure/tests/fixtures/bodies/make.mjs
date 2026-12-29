// Bodies made by Node's own fetch classes. Run in this folder: node make.mjs
// The boundary is Node's choice and differs on each run.
import { writeFileSync } from "node:fs";

async function write(name, body) {
  const response = new Response(body);
  writeFileSync(`${name}.type`, response.headers.get("content-type") + "\n");
  writeFileSync(`${name}.body`, Buffer.from(await response.arrayBuffer()));
}

await write("node-params", new URLSearchParams([
  ["note", "a b&c=d+%\r\né*~"], ["tag", "x"], ["tag", ""], ["empty", ""], ["n", "5"],
]));

const form = new FormData();
form.append("note", "one\ntwo\ré");
form.append("tag", "x");
form.append("tag", "");
form.append("meta", new Blob(['{"n":1.50}'], { type: "application/json" }), "meta.json");
form.append("file", new Blob([new Uint8Array([0, 255, 13, 10, 45, 45, 13, 10])], { type: "image/png" }), 'na\u00efve "1".png');
form.append("file", new Blob([]), "");
await write("node-form", form);

await write("node-form-empty", new FormData());
