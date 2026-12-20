# 直接扫描编译产物。压缩后的安装器无法替代对原始载荷的检查。
param([Parameter(Mandatory)][string[]]$Path)

$ErrorActionPreference = 'Stop'
$prefixes = @($HOME, (Split-Path -Parent $PSScriptRoot), $env:CARGO_HOME, $env:RUSTUP_HOME) |
    Where-Object { $_ -and [IO.Path]::IsPathRooted($_) } |
    ForEach-Object { [IO.Path]::GetFullPath($_).TrimEnd('\').Replace('\', '/') + '/' }

function Assert-CleanText([string]$Text, [string]$Name) {
    $normalized = $Text.Replace('\', '/')
    foreach ($prefix in $prefixes) {
        if ($normalized.IndexOf($prefix, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            throw "$Name 含构建机路径，已中止。"
        }
    }
    if ($normalized -match '(?i)[a-z]:/Users/[^/\x00-\x1f]+/') {
        throw "$Name 含用户目录，已中止。"
    }
}

foreach ($file in $Path) {
    $item = Get-Item -LiteralPath $file
    $bytes = [IO.File]::ReadAllBytes($item.FullName)
    Assert-CleanText ([Text.Encoding]::UTF8.GetString($bytes)) $item.Name
    # Windows 宽字符串在文件中的起始偏移也可能为奇数。
    foreach ($offset in 0, 1) {
        if ($bytes.Length -gt $offset) {
            Assert-CleanText ([Text.Encoding]::Unicode.GetString($bytes, $offset, $bytes.Length - $offset)) $item.Name
        }
    }
    Write-Host "Path check passed: $($item.Name)"
}
