# Test the release signature check embedded in docs/public/install.ps1: it
# accepts the fixture signature for its tag and rejects another tag, another
# key, another key under the release key id, a tampered file and a forged
# trusted comment. Also checks that install.ps1 rejects a version that is not
# strict semver before it reaches a URL, reports a 404 as "still publishing"
# only for the version latest.json names, asks the release tag page before
# saying a release does not exist, and names a missing file of an existing
# release. Runs under Windows
# PowerShell 5.1 and PowerShell 7.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$fixtures = Join-Path $root 'cli/tests/fixtures/selfhost'

$installer = Get-Content -Raw (Join-Path $root 'docs/public/install.ps1')
$match = [regex]::Match($installer, "(?s)\`$A4_MINISIGN_VERIFIER = @'\r?\n(.*?)\r?\n'@")
if (-not $match.Success) { throw 'no $A4_MINISIGN_VERIFIER here-string in install.ps1' }
$references = @()
if ($PSVersionTable.PSEdition -ne 'Core') { $references = @('System.Numerics') }
Add-Type -TypeDefinition $match.Groups[1].Value -ReferencedAssemblies $references

$key = (Get-Content (Join-Path $fixtures 'test-minisign.pub'))[1]
$tag = 'a4-cli-v0.0.0-test'
$checksums = [IO.File]::ReadAllBytes((Join-Path $fixtures 'checksums.txt'))
$good = [IO.File]::ReadAllText((Join-Path $fixtures 'checksums.txt.minisig'))
$wrongKey = [IO.File]::ReadAllText((Join-Path $fixtures 'checksums.txt.wrong-key.minisig'))
$tampered = [byte[]]($checksums + [byte]0x0a)
$forged = $good -replace 'trusted comment: .*', 'trusted comment: a4-cli-v9.9.9'
$lines = $wrongKey -split "`n"
$sig = [Convert]::FromBase64String($lines[1])
[Array]::Copy([Convert]::FromBase64String($key), 2, $sig, 2, 8)
$lines[1] = [Convert]::ToBase64String($sig)
$relabelled = $lines -join "`n"

$cases = @(
  @('accepts the signature for its tag', $checksums, $good, $tag, $true),
  @('rejects another tag', $checksums, $good, 'a4-cli-v0.0.1', $false),
  @('rejects another key', $checksums, $wrongKey, $tag, $false),
  @('rejects another key under the release key id', $checksums, $relabelled, $tag, $false),
  @('rejects a tampered file', $tampered, $good, $tag, $false),
  @('rejects a forged trusted comment', $checksums, $forged, 'a4-cli-v9.9.9', $false)
)
$failures = 0
foreach ($case in $cases) {
  $failure = [A4Minisign]::Verify($key, $case[1], $case[2], $case[3])
  if (($null -eq $failure) -eq $case[4]) {
    Write-Output "ok   install.ps1 verifier $($case[0])"
  } else {
    Write-Output "FAIL install.ps1 verifier $($case[0]): $failure"
    $failures++
  }
}
# Version validation and 404 wording, from the functions in install.ps1.
$ast = [System.Management.Automation.Language.Parser]::ParseInput($installer, [ref]$null, [ref]$null)
foreach ($name in @('Get-ValidVersion', 'Get-MissingReleaseMessage', 'Get-ReleaseTagState', 'Get-HttpStatus')) {
  $definition = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name }, $true)
  if ($null -eq $definition) { throw "no function $name in install.ps1" }
  Invoke-Expression $definition.Extent.Text
}
$LatestUrl = 'https://example.invalid/a4/latest.json'

foreach ($good in @(@('0.62.1', '0.62.1'), @('v0.62.1', '0.62.1'), @('1.0.0-rc.1', '1.0.0-rc.1'), @('1.0.0-0', '1.0.0-0'), @('1.0.0-0a', '1.0.0-0a'), @('1.0.0+01', '1.0.0+01'))) {
  $actual = Get-ValidVersion $good[0]
  if ($actual -eq $good[1]) { Write-Output "ok   install.ps1 accepts the version '$($good[0])'" }
  else { Write-Output "FAIL install.ps1 accepts the version '$($good[0])': got '$actual'"; $failures++ }
}
foreach ($bad in @('../../../x', ' 0.62.1', '0.62.1 ', "0.62.1`n", '0.62', 'vv0.62.1', '0.62.1/../../x', 'latest', '1.0.0-01', '1.0.0-rc.01')) {
  try {
    $actual = Get-ValidVersion $bad
    Write-Output "FAIL install.ps1 rejects the version '$bad': got '$actual'"
    $failures++
  } catch {
    if ("$_" -like '*is not a semver version*') { Write-Output "ok   install.ps1 rejects the version '$bad'" }
    else { Write-Output "FAIL install.ps1 rejects the version '$bad': $_"; $failures++ }
  }
}

$url = 'https://example.invalid/releases/download/a4-cli-v9.9.9/checksums.txt'
$exeUrl = 'https://example.invalid/releases/download/a4-cli-v9.9.9/a4-win32-x64.exe'
$messages = @(
  @('a 404 for the latest version is still publishing', (Get-MissingReleaseMessage '9.9.9' $url '9.9.9' 'checksums.txt' 'missing'), 'Release 9.9.9 is still publishing; retry in a few minutes*'),
  @('a 404 for a file of the latest version is still publishing', (Get-MissingReleaseMessage '9.9.9' $exeUrl '9.9.9' 'a4-win32-x64.exe' 'exists'), 'Release 9.9.9 is still publishing; retry in a few minutes*'),
  @('the latest version is compared case-sensitively', (Get-MissingReleaseMessage '1.0.0-rc.1' $url '1.0.0-RC.1' 'checksums.txt' 'missing'), 'a4 1.0.0-rc.1 does not exist (missing *). The latest version is 1.0.0-RC.1;*'),
  @('a 404 without a release tag does not exist', (Get-MissingReleaseMessage '9.9.9' $url '0.63.0' 'checksums.txt' 'missing'), 'a4 9.9.9 does not exist (missing *). The latest version is 0.63.0;*'),
  @('a 404 without a release tag and latest.json unreadable does not exist', (Get-MissingReleaseMessage '9.9.9' $url $null 'checksums.txt' 'missing'), 'a4 9.9.9 does not exist (missing *)'),
  @('a 404 for the first file of an existing release names the file', (Get-MissingReleaseMessage '9.9.9' $url '0.63.0' 'checksums.txt' 'exists'), 'Release 9.9.9 exists but has no checksums.txt (missing *); its files may still be uploading*'),
  @('a 404 for a later file of an existing release names the file', (Get-MissingReleaseMessage '9.9.9' $exeUrl '0.63.0' 'a4-win32-x64.exe' 'exists'), 'Release 9.9.9 exists but has no a4-win32-x64.exe (missing *)*'),
  @('a 404 with an unknown release tag claims nothing', (Get-MissingReleaseMessage '9.9.9' $url '0.63.0' 'checksums.txt' 'unknown'), 'a4 9.9.9 was not found (missing *), and whether that release exists could not be checked. The latest version is 0.63.0;*')
)
foreach ($case in $messages) {
  if ($case[1] -like $case[2]) { Write-Output "ok   install.ps1 $($case[0])" }
  else { Write-Output "FAIL install.ps1 $($case[0]): $($case[1])"; $failures++ }
}

# A file URL that is not GitHub-shaped has no tag page to ask.
$state = Get-ReleaseTagState 'http://127.0.0.1:1/a4-cli-v9.9.9/checksums.txt'
if ($state -eq 'unknown') { Write-Output 'ok   install.ps1 has no tag page for a URL that is not GitHub-shaped' }
else { Write-Output "FAIL install.ps1 has no tag page for a URL that is not GitHub-shaped: $state"; $failures++ }

if ($failures -ne 0) { throw "$failures check(s) failed" }
Write-Output "All install.ps1 signature checks passed ($($PSVersionTable.PSEdition) $($PSVersionTable.PSVersion))"
