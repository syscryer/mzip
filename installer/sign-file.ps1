# 也由 Inno Setup 调用，在卸载程序嵌入安装包前完成验签。
param(
    [Parameter(Mandatory)][string]$Path,
    [Parameter(Mandatory)][ValidatePattern('^[a-fA-F0-9]{40}$')][string]$Thumbprint,
    [switch]$VerifyOnly
)

$ErrorActionPreference = 'Stop'
$tool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
    Sort-Object FullName -Descending | Select-Object -First 1
if (-not $tool) { throw '未找到 Windows SDK x64 signtool.exe' }

if (-not $VerifyOnly) {
    & (Join-Path $PSScriptRoot 'check-paths.ps1') -Path $Path
    & $tool.FullName sign /fd SHA256 /sha1 $Thumbprint /tr http://timestamp.digicert.com /td SHA256 $Path
    if ($LASTEXITCODE -ne 0) { throw "签名或时间戳失败 ($LASTEXITCODE) $Path" }
}
& $tool.FullName verify /pa /tw $Path
if ($LASTEXITCODE -ne 0) { throw "Windows 签名或时间戳验证失败 ($LASTEXITCODE) $Path" }
$signature = Get-AuthenticodeSignature -LiteralPath $Path
if ($signature.Status -ne 'Valid') { throw "Authenticode 验签失败 ($($signature.Status)) $Path" }
if ($signature.SignerCertificate.Thumbprint -ne $Thumbprint) { throw "签名证书指纹不匹配 $Path" }
if (-not $signature.TimeStamperCertificate) { throw "缺少时间戳 $Path" }
Write-Host "Verified: $Path"
