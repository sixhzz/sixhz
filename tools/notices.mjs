// Writes THIRD-PARTY-NOTICES.txt: every crate built into the Windows executable, its licence and
// the licence texts, each distinct text once. The file is shown in the app, so it is plain text.
// With --android, the same for the Android app, in android/THIRD-PARTY-NOTICES.txt.
//
//   node tools/notices.mjs          writes the file
//   node tools/notices.mjs --check  fails if the file is not up to date
//
// Fails when a crate has no licence, or a licence has no text.

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const android = process.argv.includes("--android");
const TARGET = android ? "aarch64-linux-android" : "x86_64-pc-windows-msvc";
const WIDTH = 80;
const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const project = android ? join(root, "android") : root;
const out = join(project, "THIRD-PARTY-NOTICES.txt");

function fail(message) {
  console.error(`notices: ${message}`);
  process.exit(1);
}

function cargo(args) {
  return execFileSync("cargo", args, { cwd: project, encoding: "utf8", maxBuffer: 1 << 28 });
}

// Recognised by their words, because file names are not reliable.
const KINDS = [
  ["Apache-2.0", /Apache License,?\s+Version 2\.0,? January 2004|TERMS AND CONDITIONS FOR USE, REPRODUCTION/i],
  ["MPL-2.0", /Mozilla Public License,?\s+(Version|v\.)\s*2\.0/i],
  ["LGPL-3.0", /GNU LESSER GENERAL PUBLIC LICENSE\s+Version 3/i],
  ["GPL-2.0-only", /GNU GENERAL PUBLIC LICENSE\s+Version 2/i],
  ["Unlicense", /This is free and unencumbered software released into the public domain/i],
  ["BSL-1.0", /Boost Software License - Version 1\.0/i],
  ["Unicode-3.0", /UNICODE LICENSE V3/i],
  ["OFL-1.1", /SIL OPEN FONT LICENSE/i],
  ["Ubuntu-font-1.0", /UBUNTU FONT LICENCE/i],
  ["CDLA-Permissive-2.0", /Community Data License Agreement/i],
  ["Zlib", /altered source versions must be plainly marked/i],
  ["BSD-3-Clause", /Neither the name of/i],
  ["BSD-2-Clause", /Redistribution and use in source and binary forms/i],
  ["MIT", /Permission is hereby granted, free of charge, to any person obtaining a copy of this software/i],
  ["ISC", /provided that the above copyright notice and this permission notice appear in all copies/i],
  ["0BSD", /Permission to use, copy, modify, and\/or distribute this software for any\s+purpose with or without fee is hereby granted\.\s/i],
];

function kinds(original) {
  // Lines break anywhere.
  const text = original.replace(/\s+/g, " ");
  const found = KINDS.filter(([, words]) => words.test(text)).map(([id]) => id);
  // The BSD texts share their first clause.
  if (found.includes("BSD-3-Clause")) return found.filter((id) => id !== "BSD-2-Clause");
  return found;
}

// Lower is preferred when a crate offers a choice.
const COST = { MIT: 1, ISC: 1, Zlib: 1, "0BSD": 1, "BSD-2-Clause": 2, "BSD-3-Clause": 2, Unlicense: 3, "BSL-1.0": 3, "Apache-2.0": 10 };
const COPYLEFT = new Set(["MPL-2.0", "GPL-2.0-only", "LGPL-2.1", "LGPL-3.0"]);
const cost = (ids) => [...ids].reduce((sum, id) => sum + (COST[id] ?? (COPYLEFT.has(id) ? 100 : 5)), 0);

// A licence expression such as "(MIT OR Apache-2.0) AND Unicode-3.0", with "/" as an old OR.
function parse(expression) {
  const tokens = expression.replace(/\//g, " OR ").match(/\(|\)|[^\s()]+/g) ?? [];
  let at = 0;
  const term = () => {
    if (tokens[at] === "(") {
      at++;
      const inner = any();
      if (tokens[at++] !== ")") fail(`unbalanced licence: ${expression}`);
      return inner;
    }
    const id = tokens[at++];
    if (!id || id === ")") fail(`unreadable licence: ${expression}`);
    return { id };
  };
  const all = () => {
    const parts = [term()];
    while (tokens[at] === "AND") at++, parts.push(term());
    return parts.length === 1 ? parts[0] : { all: parts };
  };
  const any = () => {
    const parts = [all()];
    while (tokens[at] === "OR") at++, parts.push(all());
    return parts.length === 1 ? parts[0] : { any: parts };
  };
  const tree = any();
  if (at !== tokens.length) fail(`unreadable licence: ${expression}`);
  return tree;
}

// The licences to follow: all of an AND, the cheapest available one of an OR.
function choose(node, available) {
  if (node.id) return new Set([node.id]);
  if (node.all) return new Set(node.all.flatMap((n) => [...choose(n, available)]));
  const options = node.any.map((n) => choose(n, available));
  const usable = options.filter((ids) => [...ids].every(available));
  return (usable.length ? usable : options).sort((a, b) => cost(a) - cost(b))[0];
}

// "Copyright 2020 Ana", "(c) 2020 Ana", "© Ana"; not "copyright notice" in the middle of a licence.
const COPYRIGHT = /^\s*(Copyright\b(?!\s+(notice|license|and|holders?|owners?)\b)|\(c\)\s*\d{4}|©)/;

/** Copyright lines apart from the rest, which is the same for everyone under that licence. */
function split(text) {
  const lines = text.replace(/\r\n?/g, "\n").replace(/^﻿/, "").split("\n");
  const notices = lines.filter((l) => COPYRIGHT.test(l) && !/\[yyyy\]|<year>|\{yyyy\}/i.test(l));
  let body = lines.filter((l) => !COPYRIGHT.test(l)).join("\n");
  // The appendix of the Apache licence only explains how to apply it.
  const end = body.search(/END OF TERMS AND CONDITIONS/i);
  if (end >= 0) body = body.slice(0, end) + "END OF TERMS AND CONDITIONS";
  body = body.replace(/\n{3,}/g, "\n\n").trim();
  return { notices: notices.map((l) => l.trim()), body };
}

const key = (body) => body.replace(/\s+/g, " ").trim().toLowerCase();

function wrap(text, width = WIDTH) {
  const lines = [];
  for (const line of text.split("\n")) {
    if (line.length <= width) {
      lines.push(line.trimEnd());
      continue;
    }
    const indent = line.match(/^\s*/)[0];
    let current = indent;
    for (const word of line.trim().split(/\s+/)) {
      if (current.trim() && current.length + 1 + word.length > width) {
        lines.push(current);
        current = indent;
      }
      current += (current.trim() ? " " : "") + word;
    }
    lines.push(current);
  }
  return lines.join("\n");
}

const LICENCE_FILE = /^(licen[cs]e|copying|unlicense|copyright|notice)/i;

/** The licence files of a crate, and the notices of the fonts it carries. */
function files(pkg) {
  const dir = dirname(pkg.manifest_path);
  // Some keep theirs in a folder, such as LICENSES.
  const open = (path) => (statSync(path).isDirectory() ? readdirSync(path).map((n) => join(path, n)) : [path]);
  const names = readdirSync(dir).filter((n) => LICENCE_FILE.test(n)).flatMap((n) => open(join(dir, n)));
  if (pkg.license_file) names.push(join(dir, pkg.license_file));
  const fonts = join(dir, "fonts");
  const fontNotes = existsSync(fonts)
    ? readdirSync(fonts).filter((n) => n.endsWith(".txt")).sort().map((n) => join(fonts, n))
    : [];
  const read = (path) => ({ path, text: readFileSync(path, "utf8") });
  return { licences: [...new Set(names)].sort().map(read), fonts: fontNotes.map(read) };
}

const meta = JSON.parse(
  cargo(["metadata", "--offline", "--locked", "--format-version", "1", "--filter-platform", TARGET]),
);
// Metadata joins the features of the dev-dependencies in; the tree of a plain build does not.
const built = new Set(
  cargo(["tree", "--offline", "--locked", "-e", "normal", "--target", TARGET, "--prefix", "none", "-f", "{p}"])
    .split(/\r?\n/)
    .map((line) => line.split(" ").slice(0, 2).join(" ")),
);
const byId = new Map(meta.packages.map((p) => [p.id, p]));
const nodes = new Map(meta.resolve.nodes.map((n) => [n.id, n]));
const seen = new Set();
const stack = [meta.resolve.root];
while (stack.length) {
  const id = stack.pop();
  if (seen.has(id)) continue;
  seen.add(id);
  for (const dep of nodes.get(id).deps) {
    if (dep.dep_kinds.some((k) => k.kind === null)) stack.push(dep.pkg);
  }
}
seen.delete(meta.resolve.root);
const crates = [...seen]
  .map((id) => byId.get(id))
  .filter((p) => built.has(`${p.name} v${p.version}`))
  .sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version, undefined, { numeric: true }));
if (!crates.length) fail("no crates found");

// First pass: what each crate brings, and the most common text of each licence.
const uses = new Map();
for (const pkg of crates) {
  if (!pkg.license && !pkg.license_file) fail(`${pkg.name} ${pkg.version} has no licence`);
  pkg.found = files(pkg);
  pkg.own = new Map();
  pkg.notices = [];
  for (const { text } of pkg.found.licences) {
    const ids = kinds(text);
    const parts = split(text);
    pkg.notices.push(...parts.notices);
    // A file with several licences in it is only read for its copyright lines.
    if (ids.length !== 1) continue;
    pkg.own.set(ids[0], parts.body);
    const counts = uses.get(ids[0]) ?? new Map();
    const k = key(parts.body);
    const entry = counts.get(k) ?? { body: parts.body, n: 0 };
    entry.n++;
    counts.set(k, entry);
    uses.set(ids[0], counts);
  }
}
const canonical = new Map(
  [...uses].map(([id, counts]) => [id, [...counts.values()].sort((a, b) => b.n - a.n)[0].body]),
);
// Font licences are only found beside the fonts.
for (const pkg of crates) {
  for (const { text } of pkg.found.fonts) {
    const ids = kinds(text);
    if (ids.length === 1 && !pkg.own.has(ids[0]) && !canonical.has(ids[0])) {
      pkg.own.set(ids[0], split(text).body);
    }
  }
}

// Second pass: the texts each crate needs.
const texts = [];
const textIndex = new Map();
function textNumber(id, body) {
  const k = key(body);
  if (!textIndex.has(k)) {
    texts.push({ id, body, users: [] });
    textIndex.set(k, texts.length);
  }
  return textIndex.get(k);
}
for (const pkg of crates) {
  const expression = pkg.license ?? "LicenseRef-file";
  if (pkg.license) {
    const available = (id) => pkg.own.has(id) || canonical.has(id);
    pkg.chosen = choose(parse(pkg.license), available);
  } else {
    // Only a file: it is the licence.
    const file = { text: readFileSync(join(dirname(pkg.manifest_path), pkg.license_file), "utf8") };
    pkg.chosen = new Set(["LicenseRef-file"]);
    pkg.own.set("LicenseRef-file", split(file.text).body);
  }
  pkg.texts = [];
  for (const id of pkg.chosen) {
    const body = pkg.own.get(id) ?? canonical.get(id);
    if (!body) fail(`${pkg.name} ${pkg.version}: no text for ${id} (licence ${expression})`);
    const n = textNumber(id, body);
    texts[n - 1].users.push(pkg.name);
    pkg.texts.push(n);
  }
  pkg.notices = [...new Set(pkg.notices)];
}

const rule = "-".repeat(WIDTH);
const lines = [];
const say = (text = "") => lines.push(wrap(text));
say("AVISOS DE TERCEIROS");
say("===================");
say();
say(
  "O sixhz é feito com os componentes abaixo, de outros autores, que os oferecem sob as licenças " +
    "indicadas. Quando um componente dá a escolha entre licenças, a usada aqui aparece em seguida. " +
    "Os textos das licenças estão no fim deste arquivo, cada um uma só vez, com o número que os " +
    "componentes citam.",
);
say();
say(rule);
for (const pkg of crates) {
  say();
  say(`${pkg.name} ${pkg.version}`);
  const chosen = [...pkg.chosen].join(" AND ");
  const licence = pkg.license ?? `arquivo ${pkg.license_file}`;
  const used = pkg.license && chosen !== pkg.license ? `, usada ${chosen}` : "";
  say(`  ${licence}${used}: texto ${pkg.texts.map((n) => `[${n}]`).join(" ")}`);
  say(`  ${pkg.repository ?? `https://crates.io/crates/${pkg.name}/${pkg.version}`}`);
  for (const notice of pkg.notices) say(`  ${notice}`);
  if (!pkg.notices.length && pkg.authors.length) {
    say(`  Autores: ${pkg.authors.map((a) => a.replace(/\s*<[^>]*>/, "")).join(", ")}`);
  }
}
say();

const copyleft = crates.filter((p) => [...p.chosen].some((id) => COPYLEFT.has(id)));
if (copyleft.length) {
  say(rule);
  say();
  say("CÓDIGO-FONTE");
  say();
  say(
    "As licenças destes componentes pedem que o código-fonte seja oferecido junto. Eles entram no " +
      "sixhz sem modificações, e o código-fonte de cada um, na versão usada, pode ser obtido sem " +
      "custo nos endereços abaixo.",
  );
  for (const pkg of copyleft) {
    say();
    say(`  ${pkg.name} ${pkg.version} (${[...pkg.chosen].join(" AND ")})`);
    say(`    https://crates.io/crates/${pkg.name}/${pkg.version}`);
    if (pkg.repository) say(`    ${pkg.repository}`);
  }
  say();
}
for (const pkg of crates.filter((p) => p.found.fonts.length)) {
  say(rule);
  say();
  say(`FONTES EM ${pkg.name.toUpperCase()}`);
  say();
  say(`O componente ${pkg.name} traz fontes de outros autores. Os avisos delas seguem como vêm.`);
  const shown = new Set();
  for (const { path, text } of pkg.found.fonts) {
    const body = text.replace(/\r\n?/g, "\n").replace(/^﻿/, "").trim();
    if (shown.has(key(body))) continue;
    shown.add(key(body));
    say();
    say(`== ${path.split(/[\\/]/).pop()} ==`);
    say();
    // A plain licence text that is printed below anyway.
    const parts = split(body);
    const n = textIndex.get(key(parts.body));
    say(n && !parts.notices.length ? `Texto da licença: [${n}]` : body);
  }
  say();
}

// Code that was not taken as a crate but adapted into sixhz itself.
say(rule);
say();
say("CÓDIGO ADAPTADO");
say();
say(
  "O crossfeed para fones (src/crossfeed.rs) adapta o desenho do libbs2b " +
    "(https://bs2b.sourceforge.net), que é distribuído sob a licença abaixo.",
);
say();
say("Copyright (c) 2005 Boris Mikhaylov");
say();
say(
  "Permission is hereby granted, free of charge, to any person obtaining a copy of this software " +
    'and associated documentation files (the "Software"), to deal in the Software without ' +
    "restriction, including without limitation the rights to use, copy, modify, merge, publish, " +
    "distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the " +
    "Software is furnished to do so, subject to the following conditions:",
);
say();
say(
  "The above copyright notice and this permission notice shall be included in all copies or " +
    "substantial portions of the Software.",
);
say();
say(
  'THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING ' +
    "BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND " +
    "NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, " +
    "DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, " +
    "OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.",
);
say();

// The crate has a licence of its own; LAME, which it builds in, has another.
const lame = crates.find((p) => p.name === "mp3lame-sys");
if (lame) {
  say(rule);
  say();
  say("LAME");
  say();
  say(
    `O componente ${lame.name} traz o codificador de MP3 LAME (https://lame.sourceforge.io), dos ` +
      "seus autores, sem modificações. O código-fonte dele vem no próprio componente, em " +
      `https://crates.io/crates/${lame.name}/${lame.version}, sob a licença abaixo.`,
  );
  say();
  const copying = readFileSync(join(dirname(lame.manifest_path), "lame", "COPYING"), "latin1");
  say(copying.replace(/\r\n?/g, "\n").replace(/\f/g, "").trim());
  say();
}

say(rule);
say();
say("TEXTOS DAS LICENÇAS");
texts.forEach(({ id, body, users }, i) => {
  say();
  say(rule);
  say(`[${i + 1}] ${id}`);
  say(`Usado por: ${[...new Set(users)].join(", ")}`);
  say(rule);
  say();
  say(body);
});
const result = lines.join("\n").replace(/[ \t]+$/gm, "") + "\n";

if (process.argv.includes("--check")) {
  const current = existsSync(out) ? readFileSync(out, "utf8") : "";
  if (current.replace(/\r\n/g, "\n") !== result) {
    fail("THIRD-PARTY-NOTICES.txt is out of date: run node tools/notices.mjs");
  }
  console.log(`notices: up to date, ${crates.length} crates, ${texts.length} texts`);
} else {
  // An unchanged file keeps its date, so the Android app, which includes it, is not built again.
  const current = existsSync(out) ? readFileSync(out, "utf8") : "";
  if (current !== result) writeFileSync(out, result);
  console.log(`notices: ${crates.length} crates, ${texts.length} texts, ${result.length} characters`);
}
