// Prints the DLLs a Windows executable loads, one per line, from its PE header.
//
//   node tools/imports.mjs <file.exe>

import { readFileSync } from "node:fs";

const file = process.argv[2];
if (!file) {
  console.error("usage: node tools/imports.mjs <file.exe>");
  process.exit(2);
}
const pe = readFileSync(file);
const header = pe.readUInt32LE(0x3c);
if (pe.toString("latin1", header, header + 4) !== "PE\0\0") throw new Error(`${file} is not a PE file`);
const coff = header + 4;
const sectionCount = pe.readUInt16LE(coff + 2);
const optional = coff + 20;
const optionalSize = pe.readUInt16LE(coff + 16);
const magic = pe.readUInt16LE(optional);
// The data directories start later in a 64-bit header.
const directories = optional + (magic === 0x20b ? 112 : 96);
const sections = optional + optionalSize;

function offset(rva) {
  for (let i = 0; i < sectionCount; i++) {
    const s = sections + i * 40;
    const start = pe.readUInt32LE(s + 12);
    const size = Math.max(pe.readUInt32LE(s + 8), pe.readUInt32LE(s + 16));
    if (rva >= start && rva < start + size) return rva - start + pe.readUInt32LE(s + 20);
  }
  throw new Error(`address ${rva} is in no section`);
}

function name(rva) {
  const at = offset(rva);
  return pe.toString("latin1", at, pe.indexOf(0, at));
}

/** The names in a table of descriptors that ends with a zeroed one. */
function table(directory, size, nameAt) {
  const rva = pe.readUInt32LE(directories + directory * 8);
  const names = [];
  if (!rva) return names;
  for (let at = offset(rva); pe.readUInt32LE(at + nameAt); at += size) {
    names.push(name(pe.readUInt32LE(at + nameAt)));
  }
  return names;
}

for (const dll of table(1, 20, 12)) console.log(dll);
for (const dll of table(13, 32, 4)) console.log(`${dll} (delay)`);
