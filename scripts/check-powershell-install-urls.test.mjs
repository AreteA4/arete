// Windows PowerShell 5.1 (the PowerShell built into Windows) does not follow
// the 308 redirect https://arete.run/ answers with, so `irm https://arete.run/
// install.ps1 | iex` fails there; so does .NET's WebClient. www.arete.run
// redirects to arete.run, so it fails too. Every PowerShell fetch must use the
// final host, https://docs.arete.run/. curl follows 308, so the install.sh
// curl lines stay on arete.run.
//
// Runs in an always-on CI job: it scans every tracked file, and a PR that
// only touches a README or the CLI does not run the docs job.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const ROOT = execFileSync("git", ["rev-parse", "--show-toplevel"], {
  cwd: path.dirname(fileURLToPath(import.meta.url)),
  encoding: "utf8",
}).trim();
// This file names the forbidden form on purpose, for the matcher self-check.
const SELF = path
  .relative(ROOT, fileURLToPath(import.meta.url))
  .split(path.sep)
  .join("/");

const CMDLET =
  /(?<![\w$.-])(?:irm|iwr|Invoke-RestMethod|Invoke-WebRequest)(?![\w-])/gi;
// A WebClient method call; the `.` keeps a JS `downloadFile(...)` out.
const WEBCLIENT = /\.Download(?:String|File)\s*\(/gi;
// Switch parameters of Invoke-RestMethod / Invoke-WebRequest. Any other
// parameter takes a value, so the token after it is not the URL.
const SWITCHES = [
  "allowinsecureredirect",
  "allowunencryptedauthentication",
  "disablekeepalive",
  "followrellink",
  "noproxy",
  "passthru",
  "preserveauthorizationonredirect",
  "preservehttpmethodonredirect",
  "proxyusedefaultcredentials",
  "resume",
  "skipcertificatecheck",
  "skipheadervalidation",
  "skiphttperrorcheck",
  "usebasicparsing",
  "usedefaultcredentials",
];
// An assignment to `$name`. The value is captured when it is a simple literal:
// `'literal'` or `"literal"`, alone up to `;`, `|`, `#` or the end of the line.
const ASSIGNMENT =
  /\$(\w+)\s*=(?!=)(?:\s*(?:'([^']*)'|"([^"]*)")(?=\s*(?:$|[;|#])))?/g;

// A file's text, or null when it is binary. Windows PowerShell 5.1's `>` and
// Out-File write UTF-16LE with a BOM, which contains NUL bytes.
function textOf(bytes) {
  if (bytes[0] === 0xff && bytes[1] === 0xfe) return bytes.toString("utf16le");
  return bytes.includes(0) ? null : bytes.toString("utf8");
}

// A Markdown code fence line, in a Markdown or MDX file or in a doc comment
// (`//! ```powershell`). No PowerShell statement starts like one.
const FENCE = /^[^\w`~]*(?:`{3}|~{3})/;

// Skips the whitespace and PowerShell comments (`#` to the end of the line,
// `<# ... #>` blocks) from index `i` of `text`, which starts inside a block
// when `inBlock`. Returns the index after the last comment, or the length of
// `text` when nothing but whitespace and comments is left, and whether
// `text` ends inside a block.
function skipComments(text, i, inBlock) {
  for (;;) {
    if (inBlock) {
      const end = text.indexOf("#>", i);
      if (end < 0) return [text.length, true];
      i = end + 2;
    }
    let j = i;
    while (/\s/.test(text[j] ?? "")) j++;
    inBlock = text.startsWith("<#", j);
    if (!inBlock) {
      return [j === text.length || text[j] === "#" ? text.length : i, false];
    }
    i = j + 2;
  }
}

// The WebClient call `line` ends inside, before its first argument: nothing
// but whitespace and comments follows its open parenthesis. Returns the index
// after that parenthesis and whether the line ends inside a `<# ... #>`
// block, or null when the line ends inside no such call.
function openCall(line) {
  let from = 0;
  for (const m of line.matchAll(WEBCLIENT)) {
    if (m.index < from) continue; // inside a comment that was skipped
    const paren = m.index + m[0].length;
    const [at, inBlock] = skipComments(line, paren, false);
    if (at === line.length) return [paren, inBlock];
    from = at;
  }
  return null;
}

// Joins PowerShell line continuations into logical lines, each with the
// number of its first physical line. A continuation is a backtick after
// whitespace (or alone) at the end of a line, optionally followed by spaces or
// tabs. The backtick must follow whitespace so that markdown inline code that
// closes at the end of a line (`irm`) is not joined to the next line. A
// WebClient call whose open parenthesis ends a line also continues, without a
// backtick, to the line holding its first argument: the blank lines and the
// comments between the parenthesis and that argument are left out.
// A code fence line is never joined to another line and is marked `fence`:
// it ends one snippet and starts the next.
function logicalLines(text) {
  const lines = [];
  let pending = null;
  // While a WebClient call waits for its first argument, whether a
  // `<# ... #>` block is open; null otherwise.
  let waiting = null;
  text.split(/\r?\n/).forEach((physical, i) => {
    if (FENCE.test(physical)) {
      if (pending) lines.push(pending);
      lines.push({ line: i + 1, text: physical, fence: true });
      pending = null;
      waiting = null;
      return;
    }
    pending ??= { line: i + 1, text: "" };
    let line = physical;
    if (waiting !== null) {
      const [at, inBlock] = skipComments(physical, 0, waiting);
      line = physical.slice(at);
      waiting = line ? null : inBlock;
      if (!line) return;
    }
    const continued = /(^|\s)`[ \t]*$/.exec(line);
    if (continued) {
      pending.text += line.slice(0, continued.index) + " ";
      return;
    }
    const call = openCall(line);
    if (call) {
      pending.text += line.slice(0, call[0]) + " ";
      waiting = call[1];
      return;
    }
    pending.text += line;
    lines.push(pending);
    pending = null;
  });
  if (pending) lines.push(pending);
  return lines;
}

// One PowerShell value starting at `i`: a quoted string (its content), a
// balanced (), {}, [], @() or @{} group (its source), or a bare word.
// Returns [value, next index].
function readValue(text, i) {
  const quote = text[i];
  if (quote === "'" || quote === '"') {
    let j = i + 1;
    while (j < text.length) {
      if (quote === '"' && text[j] === "`") j += 2;
      else if (text[j] === quote && text[j + 1] === quote) j += 2;
      else if (text[j] === quote) break;
      else j++;
    }
    return [text.slice(i + 1, j), j + 1];
  }
  const start = i;
  if (text[i] === "@" && "({".includes(text[i + 1])) i++;
  if ("({[".includes(text[i])) {
    let depth = 0;
    for (; i < text.length; i++) {
      if (text[i] === "'" || text[i] === '"') {
        i = readValue(text, i)[1] - 1;
      } else if ("({[".includes(text[i])) depth++;
      else if (")}]".includes(text[i]) && --depth === 0) break;
    }
    return [text.slice(start, i + 1), i + 1];
  }
  const end = text.slice(i).search(/[\s|;,)}]|$/);
  return [text.slice(i, i + end), i + end];
}

// `line` with its PowerShell comments blanked out, so that an index into one
// is an index into the other: `#` to the end of the line and `<# ... #>`
// blocks. `inBlock` says whether the line starts inside a block; the second
// value returned says whether it ends inside one. A `#` inside a quoted
// string or inside a word (`a#b`) does not start a comment.
function withoutComments(line, inBlock) {
  if (!inBlock && !line.includes("#")) return [line, false];
  let code = "";
  let i = 0;
  while (i < line.length) {
    if (inBlock) {
      const end = line.indexOf("#>", i);
      const next = end < 0 ? line.length : end + 2;
      code += " ".repeat(next - i);
      inBlock = end < 0;
      i = next;
    } else if (line[i] === "'" || line[i] === '"') {
      const next = readValue(line, i)[1];
      code += line.slice(i, next);
      i = next;
    } else if (line.startsWith("<#", i)) {
      inBlock = true;
    } else if (line[i] === "#" && /^$|[\s;|&(){},]/.test(line[i - 1] ?? "")) {
      code += " ".repeat(line.length - i);
      i = line.length;
    } else {
      code += line[i++];
    }
  }
  return [code, inBlock];
}

// The URL an argument stands for: the argument itself or, when it is a
// parenthesised group, the single literal or variable that fills the whole
// group, `('url')` or `(( $url ))`. A group that holds anything else, such
// as `('url'.Replace('a', 'b'))` or `('https://host' + $path)`, is computed:
// its value is not known here, so it is null and the call is not checked.
function unwrapped(value) {
  const open = /^(?:\(\s*)+/.exec(value);
  if (!open) return value;
  const [inner, next] = readValue(value, open[0].length);
  const close = ")".repeat(open[0].replace(/\s/g, "").length);
  return value.slice(next).replace(/\s/g, "") === close ? inner : null;
}

// The URL an Invoke-RestMethod / Invoke-WebRequest call fetches, from `text`
// (the line after the cmdlet name): the -Uri value or the first positional
// argument. Uri is the only positional parameter, so the first of either is
// the URL. Arguments end at a pipe, `;`, `,`, a closing bracket or a comment.
// Null when the call has no URL argument or a computed one.
function cmdletUrl(text) {
  let i = 0;
  for (;;) {
    while (/\s/.test(text[i] ?? "")) i++;
    if (i >= text.length || "|;,)}]#".includes(text[i])) return null;
    const param = /^-([A-Za-z]\w*)(:?)/.exec(text.slice(i));
    if (!param) return unwrapped(readValue(text, i)[0]);
    i += param[0].length;
    const name = param[1].toLowerCase();
    const isUri = name.length >= 2 && "uri".startsWith(name);
    // An exact name wins over a longer one it prefixes: -Proxy takes a value
    // although -ProxyUseDefaultCredentials is a switch.
    const isSwitch =
      !isUri && name !== "proxy" && SWITCHES.some((s) => s.startsWith(name));
    if (isSwitch && !param[2]) continue;
    // `-Uri: value` binds like `-Uri:value`.
    while (/\s/.test(text[i] ?? "")) i++;
    if (i >= text.length || "|;,)}]#".includes(text[i])) return null;
    const [value, next] = readValue(text, i);
    if (isUri) return unwrapped(value);
    i = next;
  }
}

// The URLs one logical line fetches with PowerShell, each with the index of
// its call: each cmdlet call's URL and the first argument of each WebClient
// DownloadString/DownloadFile call. A method argument is an expression, so
// one that goes on after its first value, `'url'.Replace('a', 'b')` or
// `'https://host' + $path`, is computed and is not checked either. A call's
// arguments are read from at most WINDOW characters after its name, which
// keeps a line full of cmdlet names or open brackets linear.
const WINDOW = 1024;
function fetchedUrls(line) {
  const urls = [];
  for (const m of line.matchAll(CMDLET)) {
    const start = m.index + m[0].length;
    const url = cmdletUrl(line.slice(start, start + WINDOW));
    if (url !== null) urls.push({ index: m.index, url });
  }
  for (const m of line.matchAll(WEBCLIENT)) {
    const start = m.index + m[0].length;
    const rest = line.slice(start, start + WINDOW);
    const args = rest.slice(skipComments(rest, 0, false)[0]).trimStart();
    if (!args || args[0] === ")") continue;
    const [value, next] = readValue(args, 0);
    const url = /^\s*(?:[,)]|$)/.test(args.slice(next))
      ? unwrapped(value)
      : null;
    if (url !== null) urls.push({ index: m.index, url });
  }
  return urls;
}

// Whether a URL (scheme optional: PowerShell assumes http:// for a bare
// host) points at a host that answers with a redirect PowerShell 5.1 does
// not follow.
function isRedirectingHost(url) {
  const host = /^(?:https?:\/\/)?([^/\\?#:\s'"`]*)/i
    .exec(url)[1]
    .toLowerCase()
    .replace(/\.$/, "");
  return host === "arete.run" || host === "www.arete.run";
}

// release-please copies commit subjects into changelogs, which may quote the
// old command; the changelog records history and is not documentation.
function isSkipped(file) {
  return path.posix.basename(file) === "CHANGELOG.md";
}

// `file:line: text` for each logical line of `text` that points a PowerShell
// fetch at a redirecting host. A `$name` URL argument resolves through the
// nearest preceding assignment to that variable in the same snippet, as
// PowerShell does, and only when that assignment is a simple literal
// (`$name = 'url'`): an earlier or a later value of the variable is not what
// the call fetches. Concatenations, environment variables and computed
// strings are not tracked, so a variable last assigned one of those resolves
// to nothing, and a call whose variable resolves to nothing is not reported.
// A snippet is what lies between two code fence lines, so a whole script
// file is one snippet, and each fenced example of a Markdown file, like the
// prose between two examples, is its own: a variable of one example says
// nothing about another. An assignment inside a PowerShell comment is not an
// assignment; a fetch inside a comment is still reported, because usage
// headers document the install command in comments.
function offendersIn(file, text) {
  if (isSkipped(file)) return [];
  const vars = new Map();
  let inBlock = false;
  const offenders = [];
  for (const { line, text: logical, fence } of logicalLines(text)) {
    if (fence) {
      vars.clear();
      inBlock = false;
    }
    const [code, open] = withoutComments(logical, inBlock);
    inBlock = open;
    const steps = [...code.matchAll(ASSIGNMENT), ...fetchedUrls(logical)];
    steps.sort((a, b) => a.index - b.index);
    let hit = false;
    for (const step of steps) {
      if (step.url === undefined) {
        const value = step[2] ?? step[3];
        if (value === undefined) vars.delete(step[1].toLowerCase());
        else vars.set(step[1].toLowerCase(), value);
        continue;
      }
      const variable = /^\$(\w+)$/.exec(step.url);
      const url = variable ? vars.get(variable[1].toLowerCase()) : step.url;
      if (url !== undefined && isRedirectingHost(url)) hit = true;
    }
    if (hit) offenders.push(`${file}:${line}: ${logical.trim()}`);
  }
  return offenders;
}

const flagged = (snippet) => offendersIn("snippet.ps1", snippet).length > 0;

test("files written by Windows PowerShell 5.1 are scanned, binaries are not", () => {
  const utf16 = Buffer.from(
    "\ufeffirm https://arete.run/install.ps1 | iex\r\n",
    "utf16le",
  );
  assert.ok(flagged(textOf(utf16)));
  assert.equal(textOf(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x00, 0x01])), null);
});

test("the matcher catches PowerShell fetches of arete.run, and only those", () => {
  for (const snippet of [
    "irm https://arete.run/install.ps1 | iex",
    "IRM HTTPS://ARETE.RUN/install.ps1 | iex",
    "irm http://arete.run/install.ps1 | iex",
    "iwr -useb https://arete.run/install.ps1 | iex",
    "irm arete.run/install.ps1 | iex",
    "irm 'arete.run/install.ps1' | iex",
    "& ([scriptblock]::Create((irm https://arete.run/install.ps1)))",
    "Invoke-RestMethod -Uri 'https://arete.run/install.ps1'",
    "Invoke-RestMethod -Uri:https://arete.run/install.ps1",
    "irm -Method Get https://arete.run/install.ps1",
    "Invoke-WebRequest https://arete.run/install.ps1 -OutFile i.ps1",
    "iex (New-Object Net.WebClient).DownloadString('https://arete.run/install.ps1')",
    "(New-Object Net.WebClient).DownloadFile('https://arete.run/install.ps1', 'i.ps1')",
    'die "Windows shell detected. Run in PowerShell instead: irm https://arete.run/install.ps1 | iex"',
    "irm https://www.arete.run/install.ps1 | iex",
    "irm `\n  https://arete.run/install.ps1 | iex",
    "Invoke-WebRequest -UseBasicParsing ` \r\n  -Uri https://arete.run/install.ps1",
    "irm -Uri: https://arete.run/install.ps1 | iex",
    "irm -Proxy http://proxy:8080 https://arete.run/install.ps1 | iex",
    "(New-Object Net.WebClient).DownloadString(\n  'https://arete.run/install.ps1')",
    "(New-Object Net.WebClient).DownloadString(\r\n  'https://arete.run/install.ps1')",
    "(New-Object Net.WebClient).DownloadFile(\n  'https://arete.run/install.ps1',\n  'i.ps1')",
    "$wc.DownloadString(\n\n  'https://arete.run/install.ps1')",
    "irm ('https://arete.run/install.ps1') | iex",
    "Invoke-RestMethod -Uri ('https://arete.run/install.ps1')",
    "irm (( 'https://arete.run/install.ps1' )) | iex",
    "$wc.DownloadString(('https://arete.run/install.ps1'))",
    "$u = 'https://arete.run/install.ps1'\nirm ($u) | iex",
    "$u = 'https://arete.run/install.ps1'\n$wc.DownloadFile(( $u ), 'i.ps1')",
    "$wc.DownloadString( 'https://arete.run/install.ps1' )",
  ]) {
    assert.ok(flagged(snippet), snippet);
  }
  for (const snippet of [
    "irm https://docs.arete.run/install.ps1 | iex",
    "& ([scriptblock]::Create((irm https://docs.arete.run/install.ps1)))",
    "curl -fsSL https://arete.run/install.sh | sh",
    "curl -fsSL https://arete.run/install.sh | sh  # Windows: irm https://docs.arete.run/install.ps1 | iex",
    "irm https://docs.arete.run/install.ps1 | iex; curl -fsSL https://arete.run/install.sh | sh",
    "irm https://arete.run.example/install.ps1 | iex",
    "irm https://evilarete.run/install.ps1 | iex",
    "irm docs.arete.run/install.ps1 | iex",
    "irm https://docs.arete.run/install.ps1  # key from arete.run/keys",
    "a4 firm https://arete.run/",
    "use irm (Invoke-RestMethod). Create an API key at https://arete.run/keys",
    "irm fails when https://arete.run/install.ps1 answers 308 Permanent Redirect",
    "Invoke-WebRequest -Uri https://docs.arete.run/install.ps1 -Headers @{ Referer = 'https://arete.run/' }",
    "Run `irm`\nhttps://arete.run/ is the site",
    "irm https://docs.arete.run/install.ps1 -Proxy http://arete.run/",
    'await downloadFile("https://arete.run/a4/latest.json")',
    "(New-Object Net.WebClient).DownloadString(\n  'https://docs.arete.run/install.ps1')",
    "$wc.DownloadFile(\n  'https://docs.arete.run/install.ps1',\n  'https://arete.run/')",
    "iex (irm https://docs.arete.run/install.ps1)",
    "irm ('https://docs.arete.run/install.ps1')",
    "irm ('https://docs.arete.run' + '/install.ps1') -Headers (@{ Referer = 'https://arete.run/' })",
    "irm (Get-InstallUrl 'https://arete.run/')",
    // A computed argument is not checked, whatever it computes.
    "irm ('https://arete.run/install.ps1'.Replace('://arete.', '://docs.arete.'))",
    "Invoke-RestMethod -Uri ('https://arete.run/install.ps1' -replace '://arete\\.', '://docs.arete.')",
    "$u = 'https://arete.run/install.ps1'\nirm ($u -replace '://arete\\.', '://docs.arete.')",
    "$wc.DownloadString('https://arete.run/install.ps1'.Replace('://arete.', '://docs.arete.'))",
    "$wc.DownloadFile('https://arete.run/install.ps1' -replace '://arete\\.', '://docs.arete.', 'i.ps1')",
    "irm (( 'https://arete.run' + '/install.ps1' )) | iex",
  ]) {
    assert.ok(!flagged(snippet), snippet);
  }
});

test("a line full of cmdlet names or open brackets is scanned in linear time", () => {
  const started = performance.now();
  for (const unit of [
    "irm a ",
    "irm -Method ",
    "irm (",
    "irm ((",
    "irm ((a) ",
    ".DownloadString('a'.b(",
    "irm @{ ",
    ".DownloadString((",
    ".DownloadString( # ",
    ".DownloadString(<# ",
    ".DownloadString(<# #> a) ",
    "$u = 'a' # ",
    "<# $u = 'a' #> ",
    "<# $u = 'a' ",
  ]) {
    assert.deepEqual(offendersIn("big.js", unit.repeat(10_000)), []);
  }
  // About 1 s here; the quadratic parser took over 25 s on these lines.
  assert.ok(performance.now() - started < 5_000);
});

test("a variable resolves through the nearest preceding simple literal assignment (concatenations, environment variables and computed strings are not resolved)", () => {
  assert.ok(flagged("$u = 'https://arete.run/install.ps1'\nirm $u | iex"));
  assert.ok(flagged('$U = "https://arete.run/install.ps1"\n\nirm -Uri $u'));
  assert.ok(!flagged("$u = 'https://docs.arete.run/install.ps1'\nirm $u"));
  assert.ok(
    !flagged("$site = 'https://arete.run/'\nirm https://docs.arete.run/x"),
  );
  for (const snippet of [
    "$url = 'https://docs.arete.run/install.ps1'\n$url = 'https://arete.run/install.ps1'\nirm $url",
    "$url = 'https://arete.run/install.ps1'; irm $url",
  ]) {
    assert.ok(flagged(snippet), snippet);
  }
  for (const snippet of [
    "$url = 'https://arete.run/'\n$url = 'https://docs.arete.run/install.ps1'\nirm $url",
    "$url = 'https://arete.run/'\n$url = $docs + '/install.ps1'\nirm $url",
    "irm $url\n$url = 'https://arete.run/install.ps1'",
  ]) {
    assert.ok(!flagged(snippet), snippet);
  }
});

test("an assignment in a comment or in another code fence is not what a call fetches", () => {
  for (const snippet of [
    "$url = 'https://arete.run/install.ps1'\n# $url = 'https://docs.arete.run/install.ps1'\nirm $url",
    "$url = 'https://arete.run/install.ps1'\n<# $url = 'https://docs.arete.run/install.ps1' #>\nirm $url",
    "$url = 'https://arete.run/install.ps1'\n<#\n$url = 'https://docs.arete.run/install.ps1'\n#>\nirm $url",
    "$url = 'https://arete.run/install.ps1' # not the docs host\nirm $url",
    "$url = 'https://docs.arete.run/install.ps1'\n$note = ' # '; $url = 'https://arete.run/install.ps1'\nirm $url",
    "# irm https://arete.run/install.ps1 | iex",
    "<#\n  irm https://arete.run/install.ps1 | iex\n#>",
  ]) {
    assert.ok(flagged(snippet), snippet);
  }
  for (const snippet of [
    "$url = 'https://docs.arete.run/install.ps1'\n# $url = 'https://arete.run/'\nirm $url",
    "$url = 'https://docs.arete.run/install.ps1'; # $url = 'https://arete.run/'\nirm $url",
    "$url = 'https://docs.arete.run/install.ps1'\n<# $url = 'https://arete.run/' #>\nirm $url",
    "$url = 'https://docs.arete.run/install.ps1'\n<#\n$url = 'https://arete.run/'\n#>\nirm $url",
  ]) {
    assert.ok(!flagged(snippet), snippet);
  }

  assert.deepEqual(
    offendersIn(
      "README.md",
      "```powershell\n$url = 'https://arete.run/install.ps1'\nirm $url | iex\n```\n",
    ),
    ["README.md:3: irm $url | iex"],
  );
  assert.deepEqual(
    offendersIn(
      "README.md",
      "```powershell\n$url = 'https://docs.arete.run/install.ps1'\n<# never closed\n```\n\n```powershell\n$url = 'https://arete.run/install.ps1'\nirm $url\n```\n",
    ),
    ["README.md:8: irm $url"],
  );
  for (const [file, text] of [
    [
      "README.md",
      "```powershell\n$url = 'https://arete.run/'\n```\n\nAnother example:\n\n```powershell\nirm $url\n```\n",
    ],
    [
      "README.md",
      "```powershell\n$url = 'https://arete.run/'\n```\n\nThen run irm $url to install.\n",
    ],
    [
      "README.md",
      "$url = 'https://arete.run/'\n\n```powershell\nirm $url\n```\n",
    ],
    [
      "docs/install.mdx",
      "1. Old:\r\n\r\n   ~~~powershell\r\n   $url = 'https://arete.run/'\r\n   ~~~\r\n\r\n2. New:\r\n\r\n   ~~~powershell\r\n   irm $url\r\n   ~~~\r\n",
    ],
    [
      "cli/src/main.rs",
      "//! ```powershell\n//! $url = 'https://arete.run/'\n//! ```\n//!\n//! ```powershell\n//! irm $url\n//! ```\n",
    ],
  ]) {
    assert.deepEqual(offendersIn(file, text), [], text);
  }
});

test("a WebClient call that continues past its open parenthesis is reported at its first line", () => {
  assert.deepEqual(
    offendersIn(
      "a.ps1",
      "$wc = New-Object Net.WebClient\r\n$wc.DownloadString(\r\n  'https://arete.run/install.ps1')\r\nirm https://arete.run/x\r\n",
    ),
    [
      "a.ps1:2: $wc.DownloadString(   'https://arete.run/install.ps1')",
      "a.ps1:4: irm https://arete.run/x",
    ],
  );
  // Comments between the open parenthesis and the first argument are skipped.
  for (const [text, offenders] of [
    [
      "$wc = New-Object Net.WebClient\n$wc.DownloadString( # Windows installer\n  'https://arete.run/install.ps1')\n",
      ["a.ps1:2: $wc.DownloadString(   'https://arete.run/install.ps1')"],
    ],
    [
      "$wc.DownloadFile( # Windows installer\r\n  # from the site\r\n\r\n  'https://arete.run/install.ps1',\r\n  'i.ps1')\r\n",
      ["a.ps1:1: $wc.DownloadFile(   'https://arete.run/install.ps1',"],
    ],
    [
      "$wc.DownloadString( <# Windows installer #>\n  'https://arete.run/install.ps1')\n",
      ["a.ps1:1: $wc.DownloadString(   'https://arete.run/install.ps1')"],
    ],
    [
      "$wc.DownloadString( <# Windows\n  installer #> 'https://arete.run/install.ps1')\n",
      ["a.ps1:1: $wc.DownloadString(  'https://arete.run/install.ps1')"],
    ],
    [
      "$wc.DownloadString(<# installer #> 'https://arete.run/install.ps1')\n",
      [
        "a.ps1:1: $wc.DownloadString(<# installer #> 'https://arete.run/install.ps1')",
      ],
    ],
    [
      "$wc.DownloadString( # Windows installer\n  'https://docs.arete.run/install.ps1')\n",
      [],
    ],
    [
      "$wc.DownloadString( # not 'https://arete.run/install.ps1'\n  'https://docs.arete.run/install.ps1')\n",
      [],
    ],
    [
      "$wc.DownloadString( <# not 'https://arete.run/install.ps1'\n  any more #>\n  'https://docs.arete.run/install.ps1')\n",
      [],
    ],
  ]) {
    assert.deepEqual(offendersIn("a.ps1", text), offenders, text);
  }
});

test("changelogs are not scanned, other files are", () => {
  const line = "irm https://arete.run/install.ps1 | iex\n";
  assert.deepEqual(offendersIn("CHANGELOG.md", line), []);
  assert.deepEqual(offendersIn("cli/CHANGELOG.md", line), []);
  assert.deepEqual(offendersIn("README.md", line), [
    "README.md:1: irm https://arete.run/install.ps1 | iex",
  ]);
  assert.deepEqual(offendersIn("docs/README.md", "x\n" + line), [
    "docs/README.md:2: irm https://arete.run/install.ps1 | iex",
  ]);
});

test("no tracked file points PowerShell at the arete.run redirect", () => {
  const files = execFileSync("git", ["ls-files", "-z"], {
    cwd: ROOT,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  })
    .split("\0")
    .filter((file) => file && file !== SELF);
  const offenders = [];
  for (const file of files) {
    let bytes;
    try {
      bytes = readFileSync(path.join(ROOT, file));
    } catch {
      continue; // deleted in the working tree, or a submodule directory
    }
    const text = textOf(bytes);
    if (text === null) continue; // binary
    offenders.push(...offendersIn(file, text));
  }
  assert.ok(
    offenders.length === 0,
    "Windows PowerShell 5.1 does not follow the 308 redirect https://arete.run/ " +
      "answers with; use https://docs.arete.run/ for PowerShell fetches:\n" +
      offenders.join("\n"),
  );
});
