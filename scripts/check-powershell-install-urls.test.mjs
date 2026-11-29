// Windows PowerShell 5.1 (the PowerShell built into Windows) does not follow
// the 308 redirect https://arete.run/ answers with, so `irm https://arete.run/
// install.ps1 | iex` fails there; so does .NET's WebClient. www.arete.run
// redirects to arete.run, so it fails too. Every PowerShell fetch must use the
// final host, https://docs.arete.run/. curl follows 308, so the install.sh
// curl lines stay on arete.run.
//
// Only a URL written out as the argument is checked. A fetch through a
// variable (`irm $url`) is not, like any other computed argument: knowing
// which assignment a call sees takes PowerShell's scopes, comments,
// here-strings and pipelines, and every shortcut either failed a valid
// command or missed a bad one. The install commands this guard exists for
// are written with literal URLs.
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
// Switch parameters of Invoke-RestMethod / Invoke-WebRequest, with the common
// parameters -Debug (-db) and -Verbose (-vb). Any other parameter takes a
// value, so the token after it is not the URL.
const SWITCHES = [
  "allowinsecureredirect",
  "allowunencryptedauthentication",
  "db",
  "debug",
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
  "vb",
  "verbose",
];

// A file's text, or null when it is binary. Windows PowerShell 5.1's `>` and
// Out-File write UTF-16LE with a BOM, which contains NUL bytes.
function textOf(bytes) {
  if (bytes[0] === 0xff && bytes[1] === 0xfe) return bytes.toString("utf16le");
  return bytes.includes(0) ? null : bytes.toString("utf8");
}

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

// The index of the next token of `text` at or after `i`, past whitespace and
// comments: the length of `text` when there is none.
function nextToken(text, i) {
  i = skipComments(text, i, false)[0];
  while (/\s/.test(text[i] ?? "")) i++;
  return i;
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
function logicalLines(text) {
  const lines = [];
  let pending = null;
  // While a WebClient call waits for its first argument, whether a
  // `<# ... #>` block is open; null otherwise.
  let waiting = null;
  text.split(/\r?\n/).forEach((physical, i) => {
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
      if (text.startsWith("<#", i)) {
        // The quotes and brackets of a comment are not the group's.
        const end = text.indexOf("#>", i + 2);
        i = end < 0 ? text.length : end + 1;
      } else if (text[i] === "'" || text[i] === '"') {
        i = readValue(text, i)[1] - 1;
      } else if ("({[".includes(text[i])) depth++;
      else if (")}]".includes(text[i]) && --depth === 0) break;
    }
    return [text.slice(start, i + 1), i + 1];
  }
  const end = text.slice(i).search(/[\s|;,)}]|$/);
  return [text.slice(i, i + end), i + end];
}

// The URL an argument stands for: the argument itself or, when it is a
// parenthesised group, the single value that fills the whole group,
// comments aside: `('url')`, `(( 'url' ))` or `(<# old #> 'url')`. A group
// that holds anything else, such as `('url'.Replace('a', 'b'))` or
// `('https://host' + $path)`, is computed: its value is not known here, so
// it is null and the call is not checked.
function unwrapped(value) {
  let depth = 0;
  let i = 0;
  for (; value[i] === "("; depth++) i = nextToken(value, i + 1);
  if (!depth) return value;
  const [inner, next] = readValue(value, i);
  for (i = nextToken(value, next); value[i] === ")"; depth--) {
    i = nextToken(value, i + 1);
  }
  return depth === 0 && i === value.length ? inner : null;
}

// The URL the argument at `i` of `text` stands for, and the index after the
// argument. A quoted string or a group that goes straight on with a member
// access or an index, `'url'.Replace('a', 'b')` or `('a', 'b')[1]`, is
// computed, so its URL is null. The full stop that ends a sentence is
// followed by a space, so a command quoted in prose keeps its URL.
function argument(text, i) {
  const [value, next] = readValue(text, i);
  const computed =
    "'\"(".includes(text[i]) &&
    /^(?:\.[A-Za-z_]|\[)/.test(text.slice(next, next + 2));
  return [computed ? null : unwrapped(value), next];
}

// The URL an Invoke-RestMethod / Invoke-WebRequest call fetches, from `text`
// (the line after the cmdlet name): the -Uri value or the first positional
// argument. Uri is the only positional parameter, so the first of either is
// the URL. Arguments end at a pipe, `;`, `,`, a closing bracket or a comment.
// A splatted variable (`@options`) is no URL and is not evaluated: it is
// skipped. Null when the call has no URL argument or a computed one.
function cmdletUrl(text) {
  let i = 0;
  for (;;) {
    i = nextToken(text, i);
    if (i >= text.length || "|;,)}]".includes(text[i])) return null;
    const rest = text.slice(i);
    const splat = /^@\w+/.exec(rest);
    if (splat) {
      i += splat[0].length;
      continue;
    }
    const param = /^-([A-Za-z]\w*)(:?)/.exec(rest);
    if (!param) return argument(text, i)[0];
    i += param[0].length;
    const name = param[1].toLowerCase();
    const isUri = name.length >= 2 && "uri".startsWith(name);
    // An exact name wins over a longer one it prefixes: -Proxy takes a value
    // although -ProxyUseDefaultCredentials is a switch.
    const isSwitch =
      !isUri && name !== "proxy" && SWITCHES.some((s) => s.startsWith(name));
    if (isSwitch && !param[2]) continue;
    // `-Uri: value` binds like `-Uri:value`.
    i = nextToken(text, i);
    if (i >= text.length || "|;,)}]".includes(text[i])) return null;
    const [url, next] = argument(text, i);
    if (isUri) return url;
    i = next;
  }
}

// The URLs one logical line fetches with PowerShell: each cmdlet call's URL
// and the first argument of each WebClient DownloadString/DownloadFile call.
// A method argument is an expression, so one that goes on after its first
// value, `'url'.Replace('a', 'b')` or `'https://host' + $path`, is computed
// and is not checked either; a comment after the value is not part of it. A
// call's arguments are read from at most WINDOW characters after its name,
// which keeps a line full of cmdlet names or open brackets linear.
const WINDOW = 1024;
function fetchedUrls(line) {
  const urls = [];
  for (const m of line.matchAll(CMDLET)) {
    const start = m.index + m[0].length;
    const url = cmdletUrl(line.slice(start, start + WINDOW));
    if (url !== null) urls.push(url);
  }
  for (const m of line.matchAll(WEBCLIENT)) {
    const start = m.index + m[0].length;
    const rest = line.slice(start, start + WINDOW);
    const at = nextToken(rest, 0);
    if (at === rest.length || rest[at] === ")") continue;
    const [value, next] = readValue(rest, at);
    const end = nextToken(rest, next);
    const url =
      end === rest.length || ",)".includes(rest[end]) ? unwrapped(value) : null;
    if (url !== null) urls.push(url);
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
// fetch at a redirecting host with a literal URL. A fetch inside a comment
// is reported too, because usage headers document the install command in
// comments.
function offendersIn(file, text) {
  if (isSkipped(file)) return [];
  return logicalLines(text)
    .filter(({ text: logical }) => fetchedUrls(logical).some(isRedirectingHost))
    .map(({ line, text: logical }) => `${file}:${line}: ${logical.trim()}`);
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
    "# irm https://arete.run/install.ps1 | iex",
    "<#\n  irm https://arete.run/install.ps1 | iex\n#>",
    "$wc.DownloadString( 'https://arete.run/install.ps1' )",
    "$wc.DownloadString('https://arete.run/install.ps1' <# 308 #>)",
    "irm -Verbose https://arete.run/install.ps1 | iex",
    "iwr -UseBasicParsing -Debug https://arete.run/install.ps1",
    "irm -vb https://arete.run/install.ps1 | iex",
    "Invoke-WebRequest -Uri <# installer #> https://arete.run/install.ps1",
    "irm <# installer #> https://arete.run/install.ps1 | iex",
    "Run irm 'https://arete.run/install.ps1'. Then restart.",
    "$options = @{ UseBasicParsing = $true }; iwr @options -Uri 'https://arete.run/install.ps1'",
    "irm @options https://arete.run/install.ps1 | iex",
    "irm (<# Windows installer #> 'https://arete.run/install.ps1')",
    "irm ('https://arete.run/install.ps1' <# 308 #>) | iex",
    "Invoke-RestMethod -Uri ( <# old #> 'https://arete.run/install.ps1' <# 308 #> )",
    "irm (<# the site's installer :) #> 'https://arete.run/install.ps1') | iex",
    "$wc.DownloadString((<# old #> 'https://arete.run/install.ps1'))",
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
    "$wc.DownloadString('https://arete.run/install.ps1'.Replace('://arete.', '://docs.arete.'))",
    "$wc.DownloadFile('https://arete.run/install.ps1' -replace '://arete\\.', '://docs.arete.', 'i.ps1')",
    "irm (( 'https://arete.run' + '/install.ps1' )) | iex",
    "irm 'https://arete.run/install.ps1'.Replace('://arete.', '://docs.arete.') | iex",
    "irm ('https://arete.run/install.ps1').Replace('://arete.', '://docs.arete.') | iex",
    "irm -Uri ('https://arete.run/', 'https://docs.arete.run/install.ps1')[1]",
    "irm -ErrorAction Stop https://docs.arete.run/install.ps1 # not https://arete.run/",
    "irm (<# old #> 'https://arete.run/install.ps1'.Replace('://arete.', '://docs.arete.'))",
    "irm ('https://arete.run' <# host #> + '/install.ps1') | iex",
    "irm (<# not 'https://arete.run/' #> 'https://docs.arete.run/install.ps1')",
    // A splat is skipped, not evaluated.
    "iwr @options -Uri 'https://docs.arete.run/install.ps1'",
    "$options = @{ Uri = 'https://arete.run/install.ps1' }; iwr @options",
    // Nor is a fetch through a variable, whatever was assigned to it.
    "$u = 'https://arete.run/install.ps1'\nirm $u | iex",
    "$u = 'https://arete.run/install.ps1'; Invoke-WebRequest -Uri $u",
    "$u = 'https://arete.run/install.ps1'\nirm ($u) | iex",
    "$u = 'https://arete.run/install.ps1'\n$wc.DownloadFile(( $u ), 'i.ps1')",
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
    "irm <# ",
    "irm <# #> ",
    "irm 'a'.b ",
    ".DownloadString('a' <# ",
    "irm @a ",
    "irm (<# ",
    "irm (<# #> ",
  ]) {
    assert.deepEqual(offendersIn("big.js", unit.repeat(10_000)), []);
  }
  // About 1 s here; the quadratic parser took over 25 s on these lines.
  assert.ok(performance.now() - started < 5_000);
});

test("a call that continues on the next line is reported at its first line", () => {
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
  assert.deepEqual(
    offendersIn(
      "a.ps1",
      "$x = 1\r\nirm `\r\n  https://arete.run/install.ps1 | iex\r\n",
    ),
    ["a.ps1:2: irm   https://arete.run/install.ps1 | iex"],
  );
  // Comments between the open parenthesis and the first argument are
  // skipped, and so is one after the first argument.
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
      "$wc.DownloadString(\n  'https://arete.run/install.ps1' # Windows installer\n)\n",
      [
        "a.ps1:1: $wc.DownloadString(   'https://arete.run/install.ps1' # Windows installer",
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
    [
      "$wc.DownloadString(\n  'https://docs.arete.run/install.ps1' # not https://arete.run/\n)\n",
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
