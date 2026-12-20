# 从仓库根目录运行 powershell -NoProfile -File installer\build-signed.ps1
param(
    [ValidatePattern('^[a-fA-F0-9]{40}$')][string]$Thumbprint
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$now = Get-Date
$certs = @(Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert | Where-Object {
    if (-not $_.HasPrivateKey -or $_.NotBefore -gt $now -or $_.NotAfter -le $now) { return $false }
    if ($Thumbprint) { return $_.Thumbprint -eq $Thumbprint }
    $_.Subject -eq 'CN=mzip' -and $_.Issuer -eq $_.Subject
})
if ($certs.Count -ne 1) {
    throw "找到 $($certs.Count) 张匹配的代码签名证书，需要一张有效且带私钥的证书。请检查 CurrentUser\My 或指定 -Thumbprint。"
}
$cert = $certs[0]
Write-Host "Signer: $($cert.Subject) [$($cert.Thumbprint)]"
if ($cert.Issuer -eq $cert.Subject) { Write-Warning '自签名开发包，仅供本机测试。' }

$iscc = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
    (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source
) | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
if (-not $iscc) { throw '未找到 Inno Setup 6，请安装或将 ISCC.exe 添加到 PATH。' }

$stage = Join-Path $root "target\signed\$([guid]::NewGuid().ToString('N'))"
$output = Join-Path $stage 'output'
$sign = Join-Path $PSScriptRoot 'sign-file.ps1'
New-Item -ItemType Directory -Path $output -Force | Out-Null
Push-Location -LiteralPath $root
try {
    & (Join-Path $PSScriptRoot 'build-release.ps1')

    $package = Join-Path $PSScriptRoot 'explorer\package.ps1'
    $msix = Join-Path $stage 'mzip.sparse.msix'
    & $package -Command pack -PackagePath $msix -Publisher $cert.Subject
    & $sign -Path $msix -Thumbprint $cert.Thumbprint
    foreach ($source in $package, 'target\release\mzip-ui.exe', 'target\release\mzip.exe', 'target\release\mzip_explorer.dll') {
        $copy = Copy-Item -LiteralPath $source -Destination $stage -PassThru
        & $sign -Path $copy.FullName -Thumbprint $cert.Thumbprint
    }

    # ISCC 用 $q 表示引号，用 $f 传递带引号的待签文件路径。
    $command = '$q{0}\System32\WindowsPowerShell\v1.0\powershell.exe$q -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $q{1}$q -Thumbprint {2} -Path $f' -f
        $env:SystemRoot, $sign.Replace('$', '$$'), $cert.Thumbprint
    & $iscc "/DMzipSignedDir=$stage" "/O$output" "/Smzip=$command" (Join-Path $PSScriptRoot 'mzip.iss')
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup 编译或签名失败 ($LASTEXITCODE)" }

    $setup = Get-ChildItem -LiteralPath $output -Filter 'mzip-setup-*.exe' -File
    if (@($setup).Count -ne 1) { throw '未找到唯一的安装包。' }
    & $sign -Path $setup.FullName -Thumbprint $cert.Thumbprint -VerifyOnly
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $setup.FullName).Hash.ToLowerInvariant()
    Set-Content -LiteralPath "$($setup.FullName).sha256" -Encoding ASCII -Value "$hash  $($setup.Name)"

    $releases = Join-Path $PSScriptRoot 'output'
    New-Item -ItemType Directory -Force -Path $releases | Out-Null
    $destination = Join-Path $releases (Get-Date -Format 'yyyy-MM-dd-HHmmss-fff')
    [IO.Directory]::Move($output, $destination)
    Write-Host "Signed installer: $destination\$($setup.Name)"
    Write-Host "SHA256: $hash"
} finally {
    Pop-Location
    Remove-Item -LiteralPath $stage -Recurse -Force
}
