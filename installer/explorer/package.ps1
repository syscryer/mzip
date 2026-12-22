# mzip Windows 11 右键菜单稀疏包：打包、签名、注册一体化脚本。
#
# 用法（在仓库根或任意目录均可，脚本自行定位仓库根）：
#   powershell -NoProfile -ExecutionPolicy Bypass -File installer\explorer\package.ps1 -Command make-cert
#   powershell ... -Command pack
#   powershell ... -Command sign
#   powershell ... -Command register            # 默认外部目录 target\release
#   powershell ... -Command register -ExternalLocation "C:\...\mzip"
#   powershell ... -Command unregister
#   powershell ... -Command restart-explorer    # DLL 更新后刷新 Explorer 缓存
#
# 说明：
# - make-cert 创建自签名开发证书（CN=mzip，5 年），并导入
#   LocalMachine\TrustedPeople（会触发一次 UAC 提权窗口）。
#   自签名证书仅本机可信，正式分发需换成真实代码签名证书。
# - 包内容包含清单、图标和资源索引；exe/dll 在外部目录（-ExternalLocation）。
# - 全程 PowerShell，避免 Git Bash 的 MSYS 路径转换问题。

param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('make-cert', 'pack', 'sign', 'register', 'unregister', 'restart-explorer')]
    [string]$Command,

    # 外部目录：默认 target\release（开发注册）；安装包接入后传安装目录。
    [string]$ExternalLocation,

    # 稀疏包路径：开发默认 target\explorer；安装器可传已安装的 msix。
    [string]$PackagePath,

    # 签名构建只修改暂存清单，不改变仓库中的开发包身份。
    [string]$Publisher
)

$ErrorActionPreference = 'Stop'
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$ExplorerDir = Join-Path $RepoRoot 'installer\explorer'
$OutDir = Join-Path $RepoRoot 'target\explorer'
$MsixPath = if ($PackagePath) { $PackagePath } else { Join-Path $OutDir 'mzip.sparse.msix' }
$CerPath = Join-Path $OutDir 'mzip-dev.cer'
$CertSubject = 'CN=mzip'
$PackageName = 'mzip.Explorer'

if ($Command -eq 'register') {
    if (-not $ExternalLocation) {
        $ExternalLocation = Join-Path $RepoRoot 'target\release'
    }
    $ExternalLocation = (Resolve-Path $ExternalLocation).Path
}

function Find-Tool([string]$Name) {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    if (-not (Test-Path $kits)) { throw "未找到 Windows SDK：$kits" }
    $tool = Get-ChildItem $kits -Recurse -Filter $Name -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match '\\x64\\' } |
        Sort-Object FullName -Descending |
        Select-Object -First 1
    if (-not $tool) { throw "SDK 中未找到 $Name" }
    return $tool.FullName
}

# Windows 用 Square44x44Logo 的 TargetSize 和 AlternateForm 选择任务栏图标。
# 三套资源缺少任何一套都可能导致系统在透明圆角下绘制强调色底板。
function New-TaskbarAssets([string]$Directory) {
    Add-Type -AssemblyName PresentationCore
    $source = Join-Path $RepoRoot 'installer\icons\m-256.png'
    foreach ($size in @(16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256)) {
        $stem = Join-Path $Directory "logo-44.targetsize-$size"
        $exact = Join-Path $RepoRoot "installer\icons\m-$size.png"
        if (Test-Path -LiteralPath $exact) {
            Copy-Item -LiteralPath $exact -Destination "$stem.png"
        } else {
            # 仅在打包时按目标像素解码现有图标，保留 alpha 通道。
            $bitmap = New-Object System.Windows.Media.Imaging.BitmapImage
            $bitmap.BeginInit()
            $bitmap.UriSource = [Uri]$source
            $bitmap.DecodePixelWidth = $size
            $bitmap.CacheOption = 'OnLoad'
            $bitmap.EndInit()
            $encoder = New-Object System.Windows.Media.Imaging.PngBitmapEncoder
            $encoder.Frames.Add([System.Windows.Media.Imaging.BitmapFrame]::Create($bitmap))
            $stream = [IO.File]::Create("$stem.png")
            try { $encoder.Save($stream) } finally { $stream.Dispose() }
        }
        foreach ($form in @('unplated', 'lightunplated')) {
            Copy-Item -LiteralPath "$stem.png" -Destination "${stem}_altform-$form.png"
        }
    }
}

function New-ResourceIndex([string]$Directory) {
    $makepri = Find-Tool 'makepri.exe'
    $work = Split-Path -Parent $Directory
    $config = Join-Path $work 'priconfig.xml'
    $index = Join-Path $work 'resources.pri'
    & $makepri createconfig /cf $config /dq lang-en-US /pv 10.0.0 /o
    if ($LASTEXITCODE -ne 0) { throw "创建 PRI 配置失败：$LASTEXITCODE" }
    & $makepri new /pr $Directory /cf $config /in $PackageName /of $index /o
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $index)) { throw "生成资源索引失败：$LASTEXITCODE" }
    Move-Item -LiteralPath $index -Destination $Directory
}

function Expand-ExternalLogos([string]$Package, [string]$Destination) {
    # 新旧资源都从待注册的 MSIX 读取，确保外部目录和包内 PRI 一致。
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $assets = Join-Path $Destination 'assets'
    New-Item -ItemType Directory -Force -Path $assets | Out-Null
    $archive = [IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $Package).Path)
    try {
        foreach ($entry in $archive.Entries) {
            if ($entry.FullName -match '^assets/logo-(44|50|150)(\.targetsize-\d+(_altform-(light)?unplated)?)?\.png$') {
                $dest = Join-Path $assets $entry.Name
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dest, $true)
            }
        }
    } finally {
        $archive.Dispose()
    }
}

function Get-DevCert {
    $cert = Get-ChildItem 'Cert:\CurrentUser\My' |
        Where-Object { $_.Subject -eq $CertSubject -and $_.HasPrivateKey } |
        Sort-Object NotAfter -Descending |
        Select-Object -First 1
    return $cert
}

switch ($Command) {
    'make-cert' {
        New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
        $cert = Get-DevCert
        if (-not $cert) {
            $cert = New-SelfSignedCertificate `
                -Type Custom -Subject $CertSubject `
                -FriendlyName 'mzip dev signing' `
                -KeyUsage DigitalSignature `
                -CertStoreLocation 'Cert:\CurrentUser\My' `
                -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}') `
                -NotAfter (Get-Date).AddYears(5)
            Write-Host "已创建开发证书：$($cert.Thumbprint)"
        }
        else {
            Write-Host "复用已有开发证书：$($cert.Thumbprint)"
        }
        Export-Certificate -Cert $cert -FilePath $CerPath | Out-Null
        $trusted = Get-ChildItem 'Cert:\LocalMachine\TrustedPeople' |
            Where-Object { $_.Thumbprint -eq $cert.Thumbprint }
        if (-not $trusted) {
            Write-Host '把证书导入 LocalMachine\TrustedPeople（弹出 UAC 提权窗口）…'
            Start-Process powershell -Verb RunAs -Wait -ArgumentList @(
                '-NoProfile', '-Command',
                "Import-Certificate -FilePath '$CerPath' -CertStoreLocation Cert:\LocalMachine\TrustedPeople"
            )
            $trusted = Get-ChildItem 'Cert:\LocalMachine\TrustedPeople' |
                Where-Object { $_.Thumbprint -eq $cert.Thumbprint }
            if (-not $trusted) { throw '证书导入 LocalMachine\TrustedPeople 失败' }
        }
        Write-Host "证书就绪（$CerPath），Publisher 必须保持 $CertSubject"
    }

    'pack' {
        $work = Join-Path $OutDir ([guid]::NewGuid().ToString('N'))
        $staging = Join-Path $work 'staging'
        New-Item -ItemType Directory -Force -Path (Join-Path $staging 'assets') | Out-Null
        try {
            $manifest = New-Object System.Xml.XmlDocument
            $manifest.Load((Join-Path $ExplorerDir 'mzip.appxmanifest'))
            if ($Publisher) { $manifest.Package.Identity.Publisher = $Publisher }
            $manifest.Save((Join-Path $staging 'AppxManifest.xml'))
            Copy-Item (Join-Path $ExplorerDir 'assets\*.png') (Join-Path $staging 'assets')
            New-TaskbarAssets (Join-Path $staging 'assets')
            New-ResourceIndex $staging
            $makeappx = Find-Tool 'makeappx.exe'
            # /nv 跳过校验：稀疏包不包含 Executable 指向的 exe。
            & $makeappx pack /nv /o /d $staging /p $MsixPath
            if ($LASTEXITCODE -ne 0) { throw "makeappx 失败：$LASTEXITCODE" }
            Write-Host "已打包：$MsixPath"
        } finally {
            Remove-Item -LiteralPath $work -Recurse -Force
        }
    }

    'sign' {
        $cert = Get-DevCert
        if (-not $cert) { throw "未找到开发证书，先运行 make-cert" }
        $signtool = Find-Tool 'signtool.exe'
        & $signtool sign /fd SHA256 /sha1 $cert.Thumbprint /tr http://timestamp.digicert.com /td SHA256 $MsixPath 2>$null
        if ($LASTEXITCODE -ne 0) {
            # 离线环境退化为不带时间戳签名。
            & $signtool sign /fd SHA256 /sha1 $cert.Thumbprint $MsixPath
            if ($LASTEXITCODE -ne 0) { throw "signtool 失败：$LASTEXITCODE" }
        }
        Write-Host "已签名：$MsixPath"
    }

    'register' {
        foreach ($name in @('mzip.exe', 'mzip-ui.exe', 'mzip_explorer.dll')) {
            $path = Join-Path $ExternalLocation $name
            if (-not (Test-Path $path)) { throw "外部目录缺少 $name（先 cargo build --release）：$path" }
        }
        if (-not (Test-Path $MsixPath)) { throw "未找到 $MsixPath（先 pack + sign）" }
        Expand-ExternalLogos $MsixPath $ExternalLocation
        $existing = Get-AppxPackage -Name $PackageName
        if ($existing) {
            Write-Host "移除旧包 $($existing.PackageFullName)"
            Remove-AppxPackage -Package $existing.PackageFullName
        }
        Add-AppxPackage -Path $MsixPath -ExternalLocation $ExternalLocation
        $pkg = Get-AppxPackage -Name $PackageName
        # PFN 落 HKCU：直接启动的普通进程无包身份，用它在
        # ms-settings:defaultapps?registeredAUMID=<PFN>!mzip 深链直达本应用默认页
        $pfnKey = 'HKCU:\Software\mzip\explorer'
        if (-not (Test-Path $pfnKey)) { New-Item -Path $pfnKey -Force | Out-Null }
        Set-ItemProperty -Path $pfnKey -Name 'PFN' -Value $pkg.PackageFamilyName
        Write-Host "已注册：$($pkg.PackageFullName)（外部目录 $ExternalLocation）"
        Write-Host "PFN 已写入 $pfnKey"
        Write-Host '如菜单未出现，运行 restart-explorer 刷新。'
    }

    'unregister' {
        $existing = Get-AppxPackage -Name $PackageName
        if ($existing) {
            Remove-AppxPackage -Package $existing.PackageFullName
            Write-Host "已注销：$($existing.PackageFullName)"
        }
        $pfnKey = 'HKCU:\Software\mzip\explorer'
        if (Test-Path $pfnKey) {
            Remove-Item -Path $pfnKey -Recurse -Force
            Write-Host "已清理 $pfnKey"
        }
        else {
            Write-Host "未发现已注册的 $PackageName"
        }
    }

    'restart-explorer' {
        Stop-Process -Name explorer -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 500
        Start-Process explorer.exe
        Write-Host 'Explorer 已重启'
    }
}
