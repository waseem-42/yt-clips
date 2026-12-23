# Makes output\ytclips_app_v3.exe, the one file to send to people.
# Needs Rust (rustup.rs) and the Visual Studio C++ build tools.
$ErrorActionPreference = 'Stop'
$project = "$PSScriptRoot\ytclips_rust_v3"
$output  = "$PSScriptRoot\..\output"
$exe     = "$output\ytclips_app_v3.exe"
$cargo   = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }

# Rust writes folder names of this PC into the exe, and with them the Windows user name. Replace them.
# (These flags replace the ones in .cargo\config.toml, so crt-static is repeated here.)
$flags = '-Ctarget-feature=+crt-static', "--remap-path-prefix=$cargo=cargo",
         "--remap-path-prefix=$project=app", "--remap-path-prefix=$env:USERPROFILE=home"
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f

# Cargo writes its progress to stderr, which must not count as an error here
$ErrorActionPreference = 'Continue'
foreach ($step in 'test', 'build') {
    cargo $step --release --manifest-path "$project\Cargo.toml"
    if ($LASTEXITCODE -ne 0) { throw "cargo $step failed." }
}
$ErrorActionPreference = 'Stop'

$built = "$project\target\release\ytclips.exe"
$text  = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($built))
if ($text.IndexOf("\$env:USERNAME\", [StringComparison]::OrdinalIgnoreCase) -ge 0) {
    throw 'The exe still contains your Windows user name. Do not share it.'
}
New-Item -ItemType Directory -Force $output | Out-Null
Copy-Item $built $exe -Force
'Ready: {0} ({1:N1} MB)' -f (Resolve-Path $exe), ((Get-Item $exe).Length / 1MB)
