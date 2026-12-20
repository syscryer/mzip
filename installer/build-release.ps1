# 在签名前重映射 Rust 源码路径。只向项目的目标配置追加参数，保留静态 CRT。
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $root
try {
    if ($env:RUSTFLAGS -or $env:CARGO_ENCODED_RUSTFLAGS) {
        throw '构建发布包时请先清除 RUSTFLAGS 和 CARGO_ENCODED_RUSTFLAGS，以免覆盖路径映射及静态 CRT 配置。'
    }
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
    $rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $HOME '.rustup' }
    $maps = [ordered]@{
        'user' = $HOME
        'rustup' = $rustupHome
        'cargo' = $cargoHome
        'workspace' = $root
    }
    $flags = foreach ($name in $maps.Keys) {
        $source = [IO.Path]::GetFullPath($maps[$name]).TrimEnd('\')
        foreach ($prefix in $source, $source.Replace('\','/')) {
            "--remap-path-prefix=$prefix=$name"
        }
    }
    # Cargo 会合并数组。以路径形式传入配置，避免 PowerShell 转义含空格或引号的路径。
    $config = Join-Path ([IO.Path]::GetTempPath()) "mzip-$([guid]::NewGuid()).toml"
    try {
        $options = 'target.x86_64-pc-windows-msvc.rustflags = ' + (ConvertTo-Json -InputObject @($flags) -Compress)
        [IO.File]::WriteAllText($config, $options)
        & cargo.exe build --locked --release --config $config --target-dir target -p mzip-ui -p mzip-cli -p mzip-explorer
        if ($LASTEXITCODE -ne 0) { throw "Cargo 编译失败 ($LASTEXITCODE)" }
    } finally {
        Remove-Item -LiteralPath $config -ErrorAction SilentlyContinue
    }
} finally {
    Pop-Location
}
$release = Join-Path $root 'target\release'
$files = 'mzip-ui.exe', 'mzip.exe', 'mzip_explorer.dll' | ForEach-Object { Join-Path $release $_ }
& (Join-Path $PSScriptRoot 'check-paths.ps1') -Path $files
