param(
    # Deprecated: kept for compatibility only. A fixed port is never used as a fallback.
    [string]$PortName = "",
    [double]$Interval = 0,
    [string]$Orientation = "",
    [switch]$Once
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$settingsPath = Join-Path $scriptDir "settings.json"
$cfgPath = Join-Path $env:APPDATA "hetao-capsule\config.toml"

function Read-ClientScreenOrientation {
    if (-not (Test-Path $cfgPath)) { return $null }
    $inScreen = $false
    foreach ($line in Get-Content $cfgPath -Encoding UTF8) {
        if ($line -match '^\s*\[([^\]]+)\]\s*$') {
            $inScreen = ($matches[1].Trim() -eq 'screen')
            continue
        }
        if ($inScreen -and $line -match '^\s*orientation\s*=\s*"([^"]+)"') { return $matches[1] }
    }
    return $null
}

function Read-ClientScreenTheme {
    if (-not (Test-Path $cfgPath)) { return $null }
    $inScreen = $false
    foreach ($line in Get-Content $cfgPath -Encoding UTF8) {
        if ($line -match '^\s*\[([^\]]+)\]\s*$') {
            $inScreen = ($matches[1].Trim() -eq 'screen')
            continue
        }
        if ($inScreen -and $line -match '^\s*theme\s*=\s*"([^"]+)"') { return $matches[1] }
    }
    return $null
}

# 刷新间隔（秒）：设置页选 1/2/3/5 秒，写进 [screen] interval
function Read-ClientScreenInterval {
    if (-not (Test-Path $cfgPath)) { return 0 }
    $inScreen = $false
    foreach ($line in Get-Content $cfgPath -Encoding UTF8) {
        if ($line -match '^\s*\[([^\]]+)\]\s*$') {
            $inScreen = ($matches[1].Trim() -eq 'screen')
            continue
        }
        if ($inScreen -and $line -match '^\s*interval\s*=\s*(\d+)') { return [double]$matches[1] }
    }
    return 0
}

$script:screenItems = @{ cpu = $true; memory = $true; gpu = $true; network = $true; disk = $true }
function Read-ClientScreenItems {
    $res = @{ cpu = $true; memory = $true; gpu = $true; network = $true; disk = $true }
    if (Test-Path $cfgPath) {
        $inScreen = $false
        foreach ($line in Get-Content $cfgPath -Encoding UTF8) {
            if ($line -match '^\s*\[([^\]]+)\]\s*$') {
                $inScreen = ($matches[1].Trim() -eq 'screen')
                continue
            }
            if ($inScreen -and $line -match '^\s*(cpu|memory|gpu|network|disk)\s*=\s*(true|false)') {
                $res[$matches[1]] = ($matches[2] -eq 'true')
            }
        }
    }
    $script:screenItems = $res
}
function Get-EnabledItems {
    $list = @()
    foreach ($k in @('cpu', 'memory', 'gpu', 'network', 'disk')) {
        if ($script:screenItems[$k]) { $list += $k }
    }
    return $list
}

# NAS 地址只复用客户端 config.toml 的 [nas] host/port，脚本不再内置默认地址。
# 地址缺失或非法时返回 $null，调用方必须跳过请求，不得回退到任何硬编码地址。
function Test-NasHost([string]$h) {
    if ([string]::IsNullOrWhiteSpace($h)) { return $false }
    $h = $h.Trim()
    if ($h.Length -gt 253) { return $false }
    # 只接受 IPv4/域名形式；拒绝协议、路径、空白、引号及 URL 特殊字符
    return ($h -match '^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$')
}

function Read-ClientNasTarget {
    if (-not (Test-Path $cfgPath)) { return $null }
    try { $text = [IO.File]::ReadAllText($cfgPath) } catch { return $null }
    $inNas = $false
    $h = ''
    $p = 0
    foreach ($line in ($text -split "`r?`n")) {
        if ($line -match '^\s*\[([^\]]+)\]\s*$') {
            $inNas = ($matches[1].Trim() -eq 'nas')
            continue
        }
        if (-not $inNas) { continue }
        if ($line -match '^\s*host\s*=\s*"([^"]*)"') { $h = $matches[1] }
        elseif ($line -match '^\s*port\s*=\s*(\d+)') {
            $pv = 0
            if ([int]::TryParse($matches[1], [ref]$pv)) { $p = $pv }
        }
    }
    if (-not (Test-NasHost $h)) { return $null }
    if ($p -lt 1 -or $p -gt 65535) { return $null }
    return [pscustomobject]@{ Host = $h.Trim(); Port = $p }
}

if (-not $Orientation) { $Orientation = Read-ClientScreenOrientation }
if (-not $Orientation) {
    if (Test-Path $settingsPath) {
        try { $Orientation = (Get-Content $settingsPath -Raw -Encoding UTF8 | ConvertFrom-Json).orientation } catch { }
    }
    if (-not $Orientation) { $Orientation = 'portrait' }
}
$validOrient = @('portrait', 'portrait-flip', 'landscape', 'landscape-flip')
if ($validOrient -notcontains $Orientation) { throw "Orientation 必须是：$($validOrient -join ' / ')" }
$orientMap = @{ 'portrait' = 0; 'portrait-flip' = 1; 'landscape' = 2; 'landscape-flip' = 3 }
$orientValue = $orientMap[$Orientation]
$isPortrait = ($orientValue -eq 0 -or $orientValue -eq 1)
if ($isPortrait) { $W = 320; $H = 480 } else { $W = 480; $H = 320 }

# ---------- 配色 ----------
function Html([string]$s) { [System.Drawing.ColorTranslator]::FromHtml($s) }

# ---------- 主题 ----------
# 每个主题一个自包含文件（配色 + 自己的布局）：themes\<名字>.ps1
# 内置：dark 深色 / bignum-light 白色大字 / light 白色 / bignum-dark 黑色大字
$themeNames = @('dark', 'bignum-light', 'light', 'bignum-dark')

function Resolve-ThemeName([string]$name) {
    if ($name -eq 'white') { return 'light' }             # 旧配置值兼容
    if ($name -eq 'official') { return 'bignum-light' }   # 浅色已改为白色大字
    if ($name -eq 'forest' -or $name -eq 'nas' -or $name -eq 'tuning') { return 'dark' }
    if ($themeNames -notcontains $name) { return 'dark' }
    return $name
}

# 把当前主题文件里的 $ThemeConfig 刷成颜色与画刷（布局函数由主题文件自己提供）
function Apply-Theme([string]$name) {
    $t = $ThemeConfig
    $script:C_BG     = Html $t.bg
    $script:C_CARD_RADIUS = if ($t.radius) { [int]$t.radius } else { 0 }
    $script:C_TITLE  = Html $t.title
    $script:C_TEXT   = Html $t.text
    $script:C_DIM    = Html $t.dim
    $script:C_GREEN  = Html $t.green
    $script:C_ORANGE = Html $t.orange
    $script:C_RED    = Html $t.red
    $script:C_BLUE   = Html $t.blue
    $script:C_PURPLE = Html $t.purple
    $script:C_CARD   = Html $t.card
    $script:C_BORDER = Html $t.border
    $script:C_BARBG  = Html $t.barBg

    foreach ($b in @($script:brText, $script:brDim, $script:brTitle, $script:brGreen, $script:brOrange,
                     $script:brRed, $script:brBlue, $script:brPurple, $script:brCard, $script:brBarBg)) {
        if ($b) { try { $b.Dispose() } catch { } }
    }
    if ($script:penBorder) { try { $script:penBorder.Dispose() } catch { } }

    $script:brText   = New-Object System.Drawing.SolidBrush $script:C_TEXT
    $script:brDim    = New-Object System.Drawing.SolidBrush $script:C_DIM
    $script:brTitle  = New-Object System.Drawing.SolidBrush $script:C_TITLE
    $script:brGreen  = New-Object System.Drawing.SolidBrush $script:C_GREEN
    $script:brOrange = New-Object System.Drawing.SolidBrush $script:C_ORANGE
    $script:brRed    = New-Object System.Drawing.SolidBrush $script:C_RED
    $script:brBlue   = New-Object System.Drawing.SolidBrush $script:C_BLUE
    $script:brPurple = New-Object System.Drawing.SolidBrush $script:C_PURPLE
    $script:brCard   = New-Object System.Drawing.SolidBrush $script:C_CARD
    $script:brBarBg  = New-Object System.Drawing.SolidBrush $script:C_BARBG
    $script:penBorder = New-Object System.Drawing.Pen $script:C_BORDER, 1
    $script:Theme = $name
}

# 按名字加载主题文件：脚本作用域 dot-source，得到 $ThemeConfig 与 Render-Theme
$Theme = Resolve-ThemeName (Read-ClientScreenTheme)
$themePath = Join-Path $scriptDir ('themes' + [IO.Path]::DirectorySeparatorChar + $Theme + '.ps1')
if (-not (Test-Path $themePath)) {
    $Theme = 'dark'
    $themePath = Join-Path $scriptDir ('themes' + [IO.Path]::DirectorySeparatorChar + 'dark.ps1')
}
if (-not (Test-Path $themePath)) { throw "主题文件缺失：$scriptDir\themes" }
. $themePath
Apply-Theme $Theme

# ---------- 电脑本机指标（供主题右列显示） ----------
# 全部用 .NET / 系统工具实现（Add-Type 的 C# 在本机偶发 CLR 崩溃，已弃用）
$script:localCpu = $null
$script:localMem = $null
$script:localGpu = $null
$script:localGpuTemp = $null
$script:localRx = $null
$script:localTx = $null
$script:lastNetBytes = $null
$script:lastNetTime = $null
$script:localGpuTick = 0
# 性能计数器：首次 NextValue 只做基线，之后每次返回区间均值
$script:perfCpu = $null
$script:perfMemAvail = $null
$script:totalMemMB = 0
$script:localTick = 0
try {
    $script:totalMemMB = [Math]::Round((Get-CimInstance Win32_ComputerSystem -ErrorAction Stop).TotalPhysicalMemory / 1MB)
} catch { }
# ---------- 字体 ----------
function Fnt([string]$name, [float]$size, $style, $unit) {
    New-Object System.Drawing.Font $name, $size, $style, $unit
}
$fHost  = Fnt 'Microsoft YaHei' 18 ([System.Drawing.FontStyle]::Bold) ([System.Drawing.GraphicsUnit]::Pixel)
$fTime  = Fnt 'Bahnschrift SemiBold' 15 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fSmall = Fnt 'Microsoft YaHei' 10 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fTitle = Fnt 'Microsoft YaHei' 11 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fValue = Fnt 'Bahnschrift SemiBold' 28 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fHuge  = Fnt 'Bahnschrift SemiBold' 46 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
# 大字主题的数字：竖屏卡片宽用 56px，横屏分三列只有约 120px 宽，用 36px 才不换行
$fHugeNum    = Fnt 'Bahnschrift SemiBold' 56 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fHugeNumMid = Fnt 'Bahnschrift SemiBold' 36 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fRing  = Fnt 'Bahnschrift SemiBold' 16 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fRingBig = Fnt 'Bahnschrift SemiBold' 18 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fSub   = Fnt 'Microsoft YaHei' 10 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fNet   = Fnt 'Bahnschrift SemiBold' 17 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fDisk  = Fnt 'Bahnschrift SemiBold' 15 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fLabel = Fnt 'Microsoft YaHei' 9 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fTemp  = Fnt 'Bahnschrift SemiBold' 12 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fVal   = Fnt 'Bahnschrift SemiBold' 14 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fValBig= Fnt 'Bahnschrift SemiBold' 22 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fTitleBig = Fnt 'Microsoft YaHei' 14 ([System.Drawing.FontStyle]::Bold) ([System.Drawing.GraphicsUnit]::Pixel)
$fLabelBig = Fnt 'Microsoft YaHei' 11 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
# 横屏双显卡片标题：12px 粗体，兼顾「电脑 CPU」完整显示与可读性
$fCardName = Fnt 'Microsoft YaHei' 12 ([System.Drawing.FontStyle]::Bold) ([System.Drawing.GraphicsUnit]::Pixel)
$fTempBig  = Fnt 'Bahnschrift SemiBold' 13 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fRingHuge = Fnt 'Bahnschrift SemiBold' 20 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fValBig2  = Fnt 'Bahnschrift SemiBold' 18 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$fSubBig   = Fnt 'Microsoft YaHei' 10 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pTitle = Fnt 'Microsoft YaHei' 13 ([System.Drawing.FontStyle]::Bold) ([System.Drawing.GraphicsUnit]::Pixel)
$pLabel = Fnt 'Microsoft YaHei' 9 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pSub   = Fnt 'Microsoft YaHei' 9 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pVal   = Fnt 'Bahnschrift SemiBold' 14 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pRing  = Fnt 'Bahnschrift SemiBold' 14 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pTemp  = Fnt 'Bahnschrift SemiBold' 12 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pTiny  = Fnt 'Microsoft YaHei' 8 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pRingHuge = Fnt 'Bahnschrift SemiBold' 18 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pTitleBig = Fnt 'Microsoft YaHei' 21 ([System.Drawing.FontStyle]::Bold) ([System.Drawing.GraphicsUnit]::Pixel)
$pRingBig = Fnt 'Bahnschrift SemiBold' 20 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pTempBig2 = Fnt 'Bahnschrift SemiBold' 19 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pTinyBig = Fnt 'Microsoft YaHei' 14 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pLabelBig2 = Fnt 'Microsoft YaHei' 14 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pValBig = Fnt 'Bahnschrift SemiBold' 21 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pHost = Fnt 'Microsoft YaHei' 20 ([System.Drawing.FontStyle]::Bold) ([System.Drawing.GraphicsUnit]::Pixel)
# 竖屏卡片较矮（项目多、每格 80px 左右）时的紧凑字号
$pTitleMid = Fnt 'Microsoft YaHei' 17 ([System.Drawing.FontStyle]::Bold) ([System.Drawing.GraphicsUnit]::Pixel)
$pLabelMid = Fnt 'Microsoft YaHei' 12 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pValMid   = Fnt 'Bahnschrift SemiBold' 17 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pTinyMid  = Fnt 'Microsoft YaHei' 12 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pRingMid  = Fnt 'Bahnschrift SemiBold' 16 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)
$pTempMid  = Fnt 'Bahnschrift SemiBold' 15 ([System.Drawing.FontStyle]::Regular) ([System.Drawing.GraphicsUnit]::Pixel)

# ---------- 历史曲线 ----------
$histLen = 60
$histRx = New-Object System.Collections.Generic.List[double]
$histTx = New-Object System.Collections.Generic.List[double]
$histRead = New-Object System.Collections.Generic.List[double]
$histWrite = New-Object System.Collections.Generic.List[double]

function Push-Hist($list, [double]$v) {
    $list.Add($v)
    if ($list.Count -gt $histLen) { $list.RemoveAt(0) }
}
function Add-History($m) {
    $net = @($m.network) | Select-Object -First 1
    $disk = Pick-Disk $m
    Push-Hist $histRx $(if ($net) { [double]$net.rx_bytes_per_sec } else { 0 })
    Push-Hist $histTx $(if ($net) { [double]$net.tx_bytes_per_sec } else { 0 })
    Push-Hist $histRead $(if ($disk) { [double]$disk.read_bytes_per_sec } else { 0 })
    Push-Hist $histWrite $(if ($disk) { [double]$disk.write_bytes_per_sec } else { 0 })
}

function Draw-Spark($g, [float]$x, [float]$y, [float]$w, [float]$h, $seriesA, $brushA, $seriesB, $brushB) {
    $penGrid = New-Object System.Drawing.Pen $C_BORDER, 1
    for ($i = 1; $i -le 3; $i++) {
        $yy = $y + ($h * $i / 4)
        $g.DrawLine($penGrid, $x, $yy, ($x + $w), $yy)
    }
    $penGrid.Dispose()
    foreach ($pair in @(@($seriesA, $brushA), @($seriesB, $brushB))) {
        $list = $pair[0]; $brush = $pair[1]
        $n = $list.Count
        if ($n -lt 1) { continue }
        $max = ($list | Measure-Object -Maximum).Maximum
        if ($max -le 0) { $max = 1 } else { $max = $max * 1.2 }
        if ($n -eq 1) {
            $px = $x + $w
            $py = $y + $h - ($h * ([Math]::Min($max, $list[0]) / $max))
            $g.FillEllipse($brush, ($px - 2), ($py - 2), 4, 4)
            continue
        }
        $pts = New-Object System.Drawing.PointF[] $n
        for ($i = 0; $i -lt $n; $i++) {
            $px = $x + ($w * $i / ($n - 1))
            $py = $y + $h - ($h * ([Math]::Min($max, $list[$i]) / $max))
            $pts[$i] = New-Object System.Drawing.PointF $px, $py
        }
        $pen = New-Object System.Drawing.Pen $brush.Color, 1.6
        $g.DrawLines($pen, $pts)
        $pen.Dispose()
    }
}

# ---------- 工具函数 ----------
function Get-Token {
    # 用 .NET 读文件：Add-Type 之后部分 cmdlet（Select-String/Get-Content）偶发崩溃
    $text = [IO.File]::ReadAllText($cfgPath)
    if ($text -match '(?m)^token = "(.+)"') { return $matches[1] }
    throw "未找到配对令牌：$cfgPath"
}

function Fmt-Pct($v) {
    if ($null -eq $v) { return "--" }
    return ("{0:N1}%" -f [double]$v)
}
function Fmt-GB($v) {
    if ($null -eq $v) { return "--" }
    return ("{0:N2} GB" -f ([double]$v / 1GB))
}
function Fmt-GBShort($v) {
    if ($null -eq $v) { return '--' }
    $b = [double]$v
    if ($b -ge 0.95GB) { return ("{0:N1}G" -f ($b / 1GB)) }
    return ("{0:N0}M" -f ($b / 1MB))
}
# 硬盘卡取当前读取量最大的那块盘；都读不到时退回第一块
function Pick-Disk($m) {
    $list = @($m.disks)
    if ($list.Count -eq 0) { return $null }
    $best = $list[0]
    foreach ($d in $list) {
        if ([double]$d.read_bytes_per_sec -gt [double]$best.read_bytes_per_sec) { $best = $d }
    }
    return $best
}
function Fmt-Rate($v) {
    if ($null -eq $v) { return "--" }
    $b = [double]$v
    if ($b -ge 1GB) { return ("{0:N1} GB/s" -f ($b / 1GB)) }
    if ($b -ge 1MB) { return ("{0:N1} MB/s" -f ($b / 1MB)) }
    if ($b -ge 1KB) { return ("{0:N1} KB/s" -f ($b / 1KB)) }
    return ("{0:N0} B/s" -f $b)
}
function UsageBrush([double]$p) {
    if ($p -ge 85) { return $brRed }
    if ($p -ge 60) { return $brOrange }
    return $brGreen
}
function TempBrush($t) {
    if ($null -eq $t) { return $brDim }
    $v = [double]$t
    if ($v -ge 80) { return $brRed }
    if ($v -ge 65) { return $brOrange }
    return $brGreen
}

function New-RoundPath([float]$x, [float]$y, [float]$w, [float]$h, [float]$r) {
    $p = New-Object System.Drawing.Drawing2D.GraphicsPath
    $d = $r * 2
    $p.AddArc($x, $y, $d, $d, 180, 90)
    $p.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $p.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $p.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $p.CloseFigure()
    return $p
}

function Draw-Text($g, [string]$s, $font, $brush, [float]$x, [float]$y, [float]$w, [float]$h, [string]$align = "Near") {
    $sf = New-Object System.Drawing.StringFormat
    $sf.Alignment = $align
    $sf.LineAlignment = "Center"
    $g.DrawString($s, $font, $brush, (New-Object System.Drawing.RectangleF $x, $y, $w, $h), $sf)
    $sf.Dispose()
}

function Draw-Card($g, [float]$x, [float]$y, [float]$w, [float]$h) {
    if ($script:C_CARD_RADIUS -lt 1) {
        # 直角主题（官方黑绿风）：直接画矩形
        $g.FillRectangle($brCard, $x, $y, $w, $h)
        $g.DrawRectangle($penBorder, $x, $y, $w, $h)
        return
    }
    $path = New-RoundPath $x $y $w $h $script:C_CARD_RADIUS
    $g.FillPath($brCard, $path)
    $g.DrawPath($penBorder, $path)
    $path.Dispose()
}

function Draw-Bar($g, [float]$x, [float]$y, [float]$w, [float]$h, [double]$pct, $brush) {
    $bgPath = New-RoundPath $x $y $w $h ($h / 2)
    $g.FillPath($brBarBg, $bgPath)
    $bgPath.Dispose()
    $fw = [Math]::Max(0, [Math]::Min($w, $w * $pct / 100))
    if ($fw -gt 1) {
        $fp = New-RoundPath $x $y $fw $h ($h / 2)
        $g.FillPath($brush, $fp)
        $fp.Dispose()
    }
}

function Draw-Ring($g, [float]$cx, [float]$cy, [float]$r, [double]$pct, $brush, [int]$thick = 6) {
    $penBg = New-Object System.Drawing.Pen $C_BARBG, $thick
    $g.DrawEllipse($penBg, ($cx - $r), ($cy - $r), ($r * 2), ($r * 2))
    $penBg.Dispose()
    $sweep = 360.0 * [Math]::Max(0, [Math]::Min(100, $pct)) / 100.0
    if ($sweep -gt 0.5) {
        $pen = New-Object System.Drawing.Pen $brush.Color, $thick
        $pen.StartCap = [System.Drawing.Drawing2D.LineCap]::Round
        $pen.EndCap = [System.Drawing.Drawing2D.LineCap]::Round
        $g.DrawArc($pen, ($cx - $r), ($cy - $r), ($r * 2), ($r * 2), -90, $sweep)
        $pen.Dispose()
    }
}


# ---------- 公共绘制 ----------
function Draw-Background($g) {
    # 竖屏用竖版图、横屏用横版图；缺哪张就退回另一张，任意分辨率都按 cover 等比铺满
    $bg = if ($isPortrait) { $script:BgImage } else { $script:BgImageWide }
    if (-not $bg) { $bg = if ($isPortrait) { $script:BgImageWide } else { $script:BgImage } }
    if ($bg) {
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $iw = [double]$bg.Width
        $ih = [double]$bg.Height
        $scale = [Math]::Max($W / $iw, $H / $ih)
        $dw = $iw * $scale; $dh = $ih * $scale
        $dx = ($W - $dw) / 2; $dy = ($H - $dh) / 2
        if ($script:BgAnchor -eq 'right') { $dx = $W - $dw }
        elseif ($script:BgAnchor -eq 'bottom') { $dy = $H - $dh }
        $g.DrawImage($bg, [float]$dx, [float]$dy, [float]$dw, [float]$dh)
        # 整体压暗，保证卡片上的字读得清
        $dim = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(52, 0, 0, 0))
        $g.FillRectangle($dim, 0, 0, $W, $H)
        $dim.Dispose()
    } else {
        $g.Clear($C_BG)
    }
}

function Render-Error([string]$msg) {
    $bmp = New-Object System.Drawing.Bitmap $W, $H
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
    $g.Clear($C_BG)
    Draw-Text $g 'NAS 连接失败' $fValue $brRed 0 ($H / 2 - 80) $W 40 "Center"
    Draw-Text $g (Get-Date -Format 'HH:mm:ss') $fTime $brDim 0 ($H / 2 - 28) $W 24 "Center"
    $short = $msg
    if ($short.Length -gt 46) { $short = $short.Substring(0, 46) + '...' }
    Draw-Text $g $short $fSmall $brDim 20 ($H / 2 + 12) ($W - 40) 18 "Center"
    $g.Dispose()
    return $bmp
}

# ---------- 发送 ----------
function Send-Frame($bmp, $port) {
    # 尺寸一律取位图自身：竖屏画面在发送前已被旋转成设备的 480×320 画布
    $bw = $bmp.Width; $bh = $bmp.Height
    $rect = New-Object System.Drawing.Rectangle 0, 0, $bw, $bh
    $data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $stride = $data.Stride
    $raw = New-Object byte[] ($stride * $bh)
    [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $raw, 0, $raw.Length)
    $bmp.UnlockBits($data)

    $px = New-Object byte[] ($bw * $bh * 2)
    $o = 0
    for ($y = 0; $y -lt $bh; $y++) {
        $row = $y * $stride
        for ($x = 0; $x -lt $bw; $x++) {
            $i = $row + $x * 4
            $b = [int]$raw[$i]; $gg = [int]$raw[$i + 1]; $r = [int]$raw[$i + 2]
            $v = ((($r -shr 3) -shl 11) -bor (($gg -shr 2) -shl 5) -bor ($b -shr 3))
            $px[$o] = [byte]($v -band 0xFF)
            $px[$o + 1] = [byte](($v -shr 8) -band 0xFF)
            $o += 2
        }
    }

    $hdr = [byte[]](0, 0, [byte](($bw - 1) -shr 6), [byte]((((($bw - 1) -band 63) -shl 2)) -bor (($bh - 1) -shr 8)), [byte](($bh - 1) -band 255), 197)
    $port.Write($hdr, 0, 6)
    $chunk = 8192; $sent = 0
    while ($sent -lt $px.Length) {
        $n = [Math]::Min($chunk, $px.Length - $sent)
        $port.Write($px, $sent, $n)
        $sent += $n
    }
}

# ---------- 主流程 ----------
$token = Get-Token
Read-ClientScreenItems

$logPath = Join-Path $scriptDir "screen.log"
function Write-Log([string]$text) {
    # 日志文件可能被更高权限的进程占用/锁定，写失败不能影响小屏刷新；
    # 用 .NET 直接写，避开 Add-Content 在 Add-Type 之后偶发的 CLR 崩溃
    try {
        $line = ('{0} {1}' -f [DateTime]::Now.ToString('yyyy-MM-dd HH:mm:ss'), $text) + "`r`n"
        [IO.File]::AppendAllText($logPath, $line, (New-Object System.Text.UTF8Encoding($false)))
    } catch { }
}
Write-Log ("start orientation=" + $Orientation)

# NAS 目标每帧从客户端配置读取；地址缺失/非法时不发送任何请求
$script:nasTarget = Read-ClientNasTarget
$script:nasWarned = $false
if (-not $script:nasTarget) { Write-Log 'NAS 地址未配置或无效，跳过 /metrics 请求' }

# 心跳文件：客户端设置页读它显示小屏连接状态（每帧覆盖写）
$statusPath = Join-Path $scriptDir "screen.status.json"
$script:comName = ''
$script:lastStatus = ''
function Write-Status([string]$state, [string]$port = '', [string]$msg = '') {
    try {
        if ($msg.Length -gt 40) { $msg = $msg.Substring(0, 40) }
        $o = [pscustomobject]@{
            state = $state
            port  = $port
            msg   = $msg
            ts    = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
        }
        $json = $o | ConvertTo-Json -Compress
        [System.IO.File]::WriteAllText($statusPath, $json, (New-Object System.Text.UTF8Encoding($false)))
        $script:lastStatus = $state
    } catch { }
}

# 端口占用后不再自动重试：等客户端写 screen.ctl（内容变了就是一次重连请求）
$ctlPath = Join-Path $scriptDir "screen.ctl"
function Get-CtlSeq {
    try {
        if (Test-Path $ctlPath) { return ([System.IO.File]::ReadAllText($ctlPath)).Trim() }
    } catch { }
    return ''
}

# pid 文件：客户端升级后靠它结束残留实例（拿不到子进程句柄时按 PID 结束）。
# screen.pid 存 PID，screen.pid.owner 存 `pid|创建时间|可执行路径`，供客户端做身份校验。
$pidPath = Join-Path $scriptDir "screen.pid"
$pidOwnerPath = Join-Path $scriptDir "screen.pid.owner"

# 校验 pid 文件指向的进程是否确实是本脚本实例：
# PID、创建时间、进程名、完整命令行（-File "<本脚本绝对路径>"）全部匹配才返回 PID。
function Get-VerifiedStalePid {
    try {
        if (-not (Test-Path $pidPath) -or -not (Test-Path $pidOwnerPath)) { return $null }
        $pidText = ([IO.File]::ReadAllText($pidPath)).Trim()
        if ($pidText -notmatch '^\d+$') { return $null }
        $targetPid = [int]$pidText
        if ($targetPid -le 4 -or $targetPid -eq $PID) { return $null }
        $parts = ([IO.File]::ReadAllText($pidOwnerPath)).Trim().Split('|')
        if ($parts.Count -lt 3) { return $null }
        if ($parts[0].Trim() -ne [string]$targetPid) { return $null }
        $proc = Get-Process -Id $targetPid -ErrorAction SilentlyContinue
        if (-not $proc) { return $null }
        if ($proc.ProcessName -ne 'powershell') { return $null }
        $start = $proc.StartTime.ToUniversalTime().ToFileTime()
        if ([string]$start -ne $parts[1].Trim()) { return $null }
        $selfPath = Join-Path $scriptDir 'screen.ps1'
        $cmd = (Get-CimInstance Win32_Process -Filter "ProcessId=$targetPid" -ErrorAction SilentlyContinue).CommandLine
        if (-not $cmd) { return $null }
        $needleQ = '-File "' + $selfPath + '"'
        $needleB = '-File ' + $selfPath
        if ($cmd.IndexOf($needleQ, [System.StringComparison]::OrdinalIgnoreCase) -lt 0 -and
            $cmd.IndexOf($needleB, [System.StringComparison]::OrdinalIgnoreCase) -lt 0) { return $null }
        return $targetPid
    } catch { return $null }
}

# 单实例：多个进程抢 COM3 会互相把端口关掉
$mutex = New-Object System.Threading.Mutex($false, "Global\HetaoCapsuleScreen")
if (-not $mutex.WaitOne(0)) {
    # 客户端异常退出后会留下旧实例，占着互斥锁和 COM3。
    # 只结束身份校验通过的实例；无法确认时宁可放弃，也不误杀其他 PowerShell。
    try {
        $stalePid = Get-VerifiedStalePid
        if ($stalePid) {
            Write-Log ("kill stale instance PID=" + $stalePid)
            Stop-Process -Id $stalePid -Force -ErrorAction SilentlyContinue
            Start-Sleep -Milliseconds 800
        } else {
            Write-Log "mutex busy, no verified stale instance; skip kill"
        }
    } catch {
        Write-Log ("[takeover] " + $_.Exception.Message)
    }
    if (-not $mutex.WaitOne(3000)) {
        Write-Log "another instance is already running, exit"
        exit
    }
    Write-Log "took over from stale instance"
}

# 写入进程身份：PID + 创建时间 + 可执行路径（获取失败就只写 PID，客户端将拒绝强杀）
try {
    Set-Content -Path $pidPath -Value $PID -Encoding ASCII
    $selfStart = ''
    try { $selfStart = (Get-Process -Id $PID -ErrorAction Stop).StartTime.ToUniversalTime().ToFileTime() } catch { }
    $selfExe = ''
    try { $selfExe = [System.Diagnostics.Process]::GetCurrentProcess().MainModule.FileName } catch { }
    if ($selfStart -and $selfExe) {
        Set-Content -Path $pidOwnerPath -Value ('{0}|{1}|{2}' -f $PID, $selfStart, $selfExe) -Encoding UTF8
    }
} catch { }

# 父进程是核桃胶囊客户端时，客户端退出（升级被杀/崩溃）就跟着退出，避免留下孤儿脚本占着 COM3
$parentPid = 0
try {
    $parentPid = [int](Get-CimInstance Win32_Process -Filter "ProcessId=$PID" -ErrorAction SilentlyContinue).ParentProcessId
} catch { }
$parentIsClient = $false
if ($parentPid -gt 0) {
    try { $parentIsClient = ((Get-Process -Id $parentPid -ErrorAction SilentlyContinue).ProcessName -eq 'hetao-capsule') } catch { }
}

function Find-ScreenPort {
    $d = Get-CimInstance Win32_SerialPort -ErrorAction SilentlyContinue | Where-Object { $_.PNPDeviceID -like '*VID_1A86&PID_5722*' } | Select-Object -First 1
    if ($d) { return $d.DeviceID }
    return $null
}

function Open-ScreenPort {
    $i = 0
    while ($true) {
        $i++
        $p = $null
        $com = ''
        # 被别的程序占用时保留 busy 状态，不要每次重试都盖回 connecting
        if ($script:lastStatus -ne 'busy') { Write-Status 'connecting' $script:comName }
        try {
            $com = Find-ScreenPort
            if (-not $com) {
                # Rule: never fall back to a fixed port (COM3) when the target device is absent.
                Write-Status 'connecting' '' 'screen device not found'
                if ($i % 5 -eq 0) { Write-Log 'screen device not found, waiting' }
                Start-Sleep -Seconds 3
                continue
            }
            $p = New-Object System.IO.Ports.SerialPort $com, 115200, 'None', 8, 'One'
            $p.Handshake = [System.IO.Ports.Handshake]::RequestToSend
            $p.DtrEnable = $true
            $p.WriteTimeout = 30000
            $p.Open()
            Start-Sleep -Milliseconds 2000
            # 不发方向命令：0x79 会把设备切到横屏导致画面错乱，设备断电默认竖屏 320×480 即正确
            # 原厂软件可能把屏幕关掉或亮度调 0，这里强制开屏 + 最高亮度
            $on = New-Object byte[] 6; $on[5] = 109; $p.Write($on, 0, 6); Start-Sleep -Milliseconds 60
            $br = New-Object byte[] 6; $br[5] = 110; $p.Write($br, 0, 6); Start-Sleep -Milliseconds 60
            Write-Log ("port open ok: " + $com)
            $script:comName = $com
            Write-Status 'streaming' $com
            return $p
        } catch {
            if ($p) { try { $p.Dispose() } catch { } }
            # 串口被占用（原厂软件/其他程序开着）单独标记，设置页据此给出提示
            $busy = $false
            $ex = $_.Exception
            while ($ex -and -not $busy) {
                if ($ex -is [System.UnauthorizedAccessException]) { $busy = $true }
                elseif ($ex.Message -match '拒绝访问|访问被拒绝|Access to the port|Access is denied|另一进程|being used by another') { $busy = $true }
                $ex = $ex.InnerException
            }
            if ($busy) {
                # 被占用：只报一次状态，然后停下来等「重新连接」，不再每 3 秒撞一次端口
                Write-Status 'busy' $com '串口被其他程序占用'
                $seq = Get-CtlSeq
                Write-Log ("port busy, paused retry (seq=" + $seq + ")")
                $tick = 0
                while ($true) {
                    Start-Sleep -Milliseconds 700
                    $tick++
                    # 心跳保鲜：设置页超过 20 秒没看到更新会判「未运行」
                    if ($tick % 7 -eq 0) { Write-Status 'busy' $com '串口被其他程序占用' }
                    if ((Get-CtlSeq) -ne $seq) { break }
                }
                Write-Log 'reconnect requested'
                $script:lastStatus = ''
                $i = 0
                continue
            }
            Write-Status 'connecting' $com
            if ($i % 5 -eq 0) { Write-Log ("port open retry $i : " + $_.Exception.Message) }
            Start-Sleep -Seconds 3
        }
    }
}

$port = Open-ScreenPort

try {
    while ($true) {
        try {
            $newOrient = Read-ClientScreenOrientation
            if ($newOrient -and $newOrient -ne $Orientation -and $validOrient -contains $newOrient) {
                $Orientation = $newOrient
                $orientValue = $orientMap[$Orientation]
                $isPortrait = ($orientValue -eq 0 -or $orientValue -eq 1)
                if ($isPortrait) { $W = 320; $H = 480 } else { $W = 480; $H = 320 }
                # 设备画布固定 480×320（方向命令不生效），方向只影响渲染与发送前的旋转，
                # 不用重开串口，下一帧直接按新方向渲染
                Write-Log ("orientation -> " + $Orientation)
            }

            # 主题热切换：客户端保存后下一帧换主题文件（配色 + 布局一起换），不用重开脚本
            $newTheme = Read-ClientScreenTheme
            if ($newTheme) {
                $newTheme = Resolve-ThemeName $newTheme
                if ($newTheme -ne $Theme) {
                    $newThemePath = Join-Path $scriptDir ('themes' + [IO.Path]::DirectorySeparatorChar + $newTheme + '.ps1')
                    if (Test-Path $newThemePath) {
                        $Theme = $newTheme
                        . $newThemePath
                        Apply-Theme $Theme
                        Write-Log ("theme -> " + $newTheme)
                    }
                }
            }

            # 刷新间隔热切换：设置页改了频率，下一帧就按新节奏走
            $newInterval = Read-ClientScreenInterval
            if ($newInterval -gt 0 -and $newInterval -ne $Interval) {
                $Interval = [Math]::Max(0.5, [Math]::Min(10.0, $newInterval))
                Write-Log ("interval -> " + $Interval)
            }

            Read-ClientScreenItems
            # 电脑本机指标：CPU/内存（CIM 性能类在本机可能挂起，暂不查询），GPU 每 5 帧一次
            try {
                $script:localTick = ($script:localTick + 1) % 3
                # 电脑网络：本机所有已连接网卡收发字节累加，按两次采样的时间差算速率
                $lrx = 0.0; $ltx = 0.0
                foreach ($ni in [System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()) {
                    if ($ni.OperationalStatus -ne 'Up') { continue }
                    if ($ni.NetworkInterfaceType -eq [System.Net.NetworkInformation.NetworkInterfaceType]::Loopback) { continue }
                    $st = $ni.GetIPv4Statistics()
                    $lrx += $st.BytesReceived; $ltx += $st.BytesSent
                }
                $nowT = [DateTime]::UtcNow
                if ($null -ne $script:lastNetBytes) {
                    $dt = ($nowT - $script:lastNetTime).TotalSeconds
                    if ($dt -gt 0) {
                        $script:localRx = [Math]::Max(0, ($lrx - $script:lastNetBytes[0]) / $dt)
                        $script:localTx = [Math]::Max(0, ($ltx - $script:lastNetBytes[1]) / $dt)
                    }
                }
                $script:lastNetBytes = @($lrx, $ltx)
                $script:lastNetTime = $nowT
                $script:localGpuTick = ($script:localGpuTick + 1) % 5
                if ($script:localGpuTick -eq 0) {
                    # 优先 nvidia-smi：一次拿到使用率与温度；没有 N 卡时回退 PDH 使用率、温度留空
                    $nv = $null
                    try { $nv = & nvidia-smi --query-gpu=utilization.gpu,temperature.gpu --format=csv,noheader,nounits 2>$null } catch { }
                    if ($nv) {
                        $parts = ([string]$nv).Trim().Split(',')
                        if ($parts.Count -ge 2) {
                            $u = 0.0; $t = 0.0
                            if ([double]::TryParse($parts[0].Trim(), [ref]$u)) { $script:localGpu = [Math]::Round($u, 1) }
                            if ([double]::TryParse($parts[1].Trim(), [ref]$t)) { $script:localGpuTemp = [int]$t }
                        }
                    } else {
                        # 没有 nvidia-smi：GPU 使用率无法获取，温度留空
                        $script:localGpu = $null
                        $script:localGpuTemp = $null
                    }
                }
            } catch { }
            # NAS 地址热更新：设置页保存后下一帧使用新地址；缺失/非法时跳过请求
            $newNas = Read-ClientNasTarget
            if ($newNas) {
                if ((-not $script:nasTarget) -or $newNas.Host -ne $script:nasTarget.Host -or $newNas.Port -ne $script:nasTarget.Port) {
                    $script:nasTarget = $newNas
                    $script:nasWarned = $false
                    Write-Log ("nas -> {0}:{1}" -f $newNas.Host, $newNas.Port)
                }
            } elseif ($script:nasTarget) {
                $script:nasTarget = $null
                $script:nasWarned = $false
                Write-Log 'NAS 地址变为未配置/无效，跳过 /metrics 请求'
            }

            if ($script:nasTarget) {
                # 禁用自动重定向：3xx 直接失败，绝不把 Authorization 头带到新地址
                $resp = Invoke-WebRequest -Uri ("http://{0}:{1}/metrics" -f $script:nasTarget.Host, $script:nasTarget.Port) -Headers @{ Authorization = "Bearer $token" } -TimeoutSec 4 -UseBasicParsing -MaximumRedirection 0
            # 301/302 会抛异常；307/308 在 PS 5.1 会原样返回 3xx，这里统一按失败处理
            if ($resp.StatusCode -ge 300 -and $resp.StatusCode -lt 400) {
                throw ("服务端返回重定向（HTTP {0}），已拒绝跟随" -f $resp.StatusCode)
            }
            $m = ([System.Text.Encoding]::UTF8.GetString($resp.RawContentStream.ToArray())) | ConvertFrom-Json
            Add-History $m
            $bmp = Render-Theme $m
            # 设备画布 480×320：横屏直接发，只有竖屏布局才需要转成 480×320
            switch ($orientValue) {
                0 { $bmp.RotateFlip([System.Drawing.RotateFlipType]::Rotate90FlipNone) }
                1 { $bmp.RotateFlip([System.Drawing.RotateFlipType]::Rotate270FlipNone) }
            }



            try {
                Send-Frame $bmp $port
                Write-Status 'streaming' $script:comName
            } catch {
                Write-Log ("[send] " + $_.Exception.Message)
                try { $port.Dispose() } catch { }
                $port = Open-ScreenPort
                Send-Frame $bmp $port
                Write-Status 'streaming' $script:comName
            }
            $bmp.Dispose()
            } elseif (-not $script:nasWarned) {
                # 地址缺失/非法：不构造 URL、不发送任何包含 Token 的请求
                $script:nasWarned = $true
                Write-Status 'error' $script:comName 'NAS 地址未配置'
                try {
                    $bmp = Render-Error 'NAS 地址未配置'
                    switch ($orientValue) {
                        0 { $bmp.RotateFlip([System.Drawing.RotateFlipType]::Rotate90FlipNone) }
                        1 { $bmp.RotateFlip([System.Drawing.RotateFlipType]::Rotate270FlipNone) }
                    }
                    Send-Frame $bmp $port
                    $bmp.Dispose()
                } catch { }
            }
        } catch {
            Write-Log ("[loop] " + $_.Exception.ToString())
            Write-Status 'error' $script:comName $_.Exception.Message
            try {
                $bmp = Render-Error $_.Exception.Message
                switch ($orientValue) {
                    0 { $bmp.RotateFlip([System.Drawing.RotateFlipType]::Rotate90FlipNone) }
                    1 { $bmp.RotateFlip([System.Drawing.RotateFlipType]::Rotate270FlipNone) }
                }
                Send-Frame $bmp $port
                $bmp.Dispose()
            } catch {
                Write-Log ("[error-frame] " + $_.Exception.ToString())
            }
            Start-Sleep -Seconds 2
        }
        if ($Once) { break }
        # 客户端已经退出（升级时被杀）：跟着退出，别留下孤儿脚本占串口
        if ($parentIsClient -and $parentPid -gt 0 -and -not (Get-Process -Id $parentPid -ErrorAction SilentlyContinue)) {
            Write-Log 'parent client exited, stop'
            break
        }
        Start-Sleep -Seconds $Interval
    }
} finally {
    try { if ($port -and $port.IsOpen) { $port.Close() } } catch { }
    try { if ($port) { $port.Dispose() } } catch { }
    try { if ((Test-Path $pidPath) -and ((Get-Content $pidPath -Raw).Trim() -eq [string]$PID)) { Remove-Item $pidPath -Force } } catch { }
    try {
        if (Test-Path $pidOwnerPath) {
            $ownerParts = ([IO.File]::ReadAllText($pidOwnerPath)).Trim().Split('|')
            if ($ownerParts[0].Trim() -eq [string]$PID) { Remove-Item $pidOwnerPath -Force }
        }
    } catch { }
    try { $mutex.ReleaseMutex() } catch { }
}
