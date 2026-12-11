param(
    [Parameter(Mandatory = $true)][string]$RustDir,
    [string]$OutDir = ''
)

$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $PSScriptRoot 'out'
}
Add-Type -AssemblyName System.Drawing

$W = 320
$H = 480
$Names = @('white', 'black', 'gray', 'rgb_blocks', 'gradient_x', 'gradient_y', 'corners', 'bars')
$BarColors = @(
    @(255, 255, 255),
    @(255, 255, 0),
    @(0, 255, 255),
    @(0, 255, 0),
    @(255, 0, 255),
    @(255, 0, 0),
    @(0, 0, 255),
    @(0, 0, 0)
)

if (-not (Test-Path $RustDir)) { throw "RustDir 不存在：$RustDir" }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

function Get-Pixel {
    param([string]$Name, [int]$X, [int]$Y)
    if ($Name -eq 'white') { return ,[int[]](255, 255, 255, 255) }
    if ($Name -eq 'black') { return ,[int[]](0, 0, 0, 255) }
    if ($Name -eq 'gray') { return ,[int[]](128, 128, 128, 255) }
    if ($Name -eq 'bars') {
        $band = [Math]::Min(7, [int][Math]::Floor(($X * 8) / $W))
        $c = $BarColors[$band]
        return ,[int[]]($c[0], $c[1], $c[2], 255)
    }
    if ($Name -eq 'rgb_blocks') {
        if ($Y -lt 160) { return ,[int[]](255, 0, 0, 255) }
        if ($Y -lt 320) { return ,[int[]](0, 255, 0, 255) }
        return ,[int[]](0, 0, 255, 255)
    }
    if ($Name -eq 'gradient_x') {
        $v = [int][Math]::Floor(($X * 255) / ($W - 1))
        return ,[int[]]($v, $v, $v, 255)
    }
    if ($Name -eq 'gradient_y') {
        $v = [int][Math]::Floor(($Y * 255) / ($H - 1))
        return ,[int[]]($v, $v, $v, 255)
    }
    if ($Name -eq 'corners') {
        if ($X -lt 64 -and $Y -lt 64) { return ,[int[]](255, 0, 0, 255) }
        if ($X -ge ($W - 64) -and $Y -lt 64) { return ,[int[]](0, 255, 0, 255) }
        if ($X -lt 64 -and $Y -ge ($H - 64)) { return ,[int[]](0, 0, 255, 255) }
        if ($X -ge ($W - 64) -and $Y -ge ($H - 64)) { return ,[int[]](255, 255, 255, 255) }
        return ,[int[]](0, 0, 0, 255)
    }
    throw "未知图案：$Name"
}

function New-SourceBitmap {
    param([string]$Name)
    $bmp = New-Object System.Drawing.Bitmap $W, $H, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $rect = New-Object System.Drawing.Rectangle 0, 0, $W, $H
    $data = $bmp.LockBits(
        $rect,
        [System.Drawing.Imaging.ImageLockMode]::WriteOnly,
        [System.Drawing.Imaging.PixelFormat]::Format32bppArgb
    )
    $stride = $data.Stride
    $raw = New-Object byte[] ($stride * $H)
    for ($y = 0; $y -lt $H; $y++) {
        $row = $y * $stride
        for ($x = 0; $x -lt $W; $x++) {
            $p = Get-Pixel -Name $Name -X $x -Y $y
            $i = $row + $x * 4
            # GDI Format32bppArgb 内存布局为 B,G,R,A
            $raw[$i] = [byte]$p[2]
            $raw[$i + 1] = [byte]$p[1]
            $raw[$i + 2] = [byte]$p[0]
            $raw[$i + 3] = [byte]$p[3]
        }
    }
    [System.Runtime.InteropServices.Marshal]::Copy($raw, 0, $data.Scan0, $raw.Length)
    $bmp.UnlockBits($data)
    return [pscustomobject]@{ Bitmap = $bmp; SourceStride = $stride }
}

function Compare-Bin {
    param([string]$PsPath, [string]$RustPath)
    if (-not (Test-Path $RustPath)) { throw "缺少 Rust 输出：$RustPath" }
    $psBytes = [System.IO.File]::ReadAllBytes($PsPath)
    $rsBytes = [System.IO.File]::ReadAllBytes($RustPath)
    $first = -1
    $limit = [Math]::Min($psBytes.Length, $rsBytes.Length)
    if ($psBytes.Length -ne $rsBytes.Length) { $first = $limit }
    else {
        for ($i = 0; $i -lt $limit; $i++) {
            if ($psBytes[$i] -ne $rsBytes[$i]) { $first = $i; break }
        }
    }
    $psHash = (Get-FileHash $PsPath -Algorithm SHA256).Hash
    $rsHash = (Get-FileHash $RustPath -Algorithm SHA256).Hash
    return [pscustomobject]@{
        Match = ($first -lt 0)
        PsLen = $psBytes.Length
        RustLen = $rsBytes.Length
        FirstDiff = $first
        PsSha = $psHash
        RustSha = $rsHash
    }
}

$mismatches = 0
foreach ($name in $Names) {
    $srcInfo = New-SourceBitmap -Name $name
    $bmp = $srcInfo.Bitmap
    $bmp.RotateFlip([System.Drawing.RotateFlipType]::Rotate90FlipNone)

    $rw = $bmp.Width
    $rh = $bmp.Height
    $rect = New-Object System.Drawing.Rectangle 0, 0, $rw, $rh
    $data = $bmp.LockBits(
        $rect,
        [System.Drawing.Imaging.ImageLockMode]::ReadOnly,
        [System.Drawing.Imaging.PixelFormat]::Format32bppArgb
    )
    $stride = $data.Stride
    $raw = New-Object byte[] ($stride * $rh)
    [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $raw, 0, $raw.Length)
    $bmp.UnlockBits($data)

    $rgba = New-Object byte[] ($rw * $rh * 4)
    $px = New-Object byte[] ($rw * $rh * 2)
    $o = 0
    $q = 0
    for ($y = 0; $y -lt $rh; $y++) {
        $row = $y * $stride
        for ($x = 0; $x -lt $rw; $x++) {
            $i = $row + $x * 4
            $b = [int]$raw[$i]
            $g = [int]$raw[$i + 1]
            $r = [int]$raw[$i + 2]
            $a = [int]$raw[$i + 3]

            $rgba[$o] = [byte]$r
            $rgba[$o + 1] = [byte]$g
            $rgba[$o + 2] = [byte]$b
            $rgba[$o + 3] = [byte]$a
            $o += 4

            $v = (((($r -shr 3) -shl 11) -bor (($g -shr 2) -shl 5)) -bor ($b -shr 3))
            $px[$q] = [byte]($v -band 0xFF)
            $px[$q + 1] = [byte](($v -shr 8) -band 0xFF)
            $q += 2
        }
    }

    $w1 = $rw - 1
    $h1 = $rh - 1
    $hdr = [byte[]](
        0,
        0,
        [byte](($w1 -shr 6) -band 0xFF),
        [byte]((($w1 -band 63) -shl 2) -bor ($h1 -shr 8)),
        [byte]($h1 -band 0xFF),
        197
    )
    $frame = New-Object byte[] ($hdr.Length + $px.Length)
    [Array]::Copy($hdr, 0, $frame, 0, $hdr.Length)
    [Array]::Copy($px, 0, $frame, $hdr.Length, $px.Length)

    [System.IO.File]::WriteAllBytes((Join-Path $OutDir "$name.rot.rgba.bin"), $rgba)
    [System.IO.File]::WriteAllBytes((Join-Path $OutDir "$name.rgb565.bin"), $px)
    [System.IO.File]::WriteAllBytes((Join-Path $OutDir "$name.frame.bin"), $frame)

    Write-Output ("PS name={0} src_stride={1} rot_stride={2} rot={3}x{4} rgba={5} rgb565={6} frame={7} header={8}" -f `
        $name, $srcInfo.SourceStride, $stride, $rw, $rh, $rgba.Length, $px.Length, $frame.Length,
        (($hdr | ForEach-Object { '{0:X2}' -f $_ }) -join ' '))

    $bmp.Dispose()

    foreach ($kind in @('rot.rgba', 'rgb565', 'frame')) {
        $cmp = Compare-Bin -PsPath (Join-Path $OutDir "$name.$kind.bin") -RustPath (Join-Path $RustDir "$name.$kind.bin")
        $mismatches += if ($cmp.Match) { 0 } else { 1 }
        Write-Output ("RESULT name={0} kind={1} match={2} ps_len={3} rust_len={4} first_diff={5} ps_sha={6} rust_sha={7}" -f `
            $name, $kind, $cmp.Match, $cmp.PsLen, $cmp.RustLen, $cmp.FirstDiff, $cmp.PsSha, $cmp.RustSha)
    }
}

Write-Output ("SUMMARY mismatches={0}" -f $mismatches)
if ($mismatches -ne 0) { exit 1 }
