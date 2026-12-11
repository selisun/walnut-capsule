# Light：白色主题（单列卡片 + 环，横屏顶栏不显示时间）
$ThemeConfig = @{
    bg = '#F4F6F8'; card = '#FFFFFF'; border = '#DCE4EC'; title = '#4A5666'
    text = '#1B2430'; dim = '#7C8698'; barBg = '#E6ECF3'
    green = '#12A26B'; orange = '#D9820B'; red = '#DC2626'; blue = '#2F6FEB'; purple = '#7C5CE0'
    radius = 10
}

function Draw-TopBar($g, $m) {
    if ($isPortrait) {
        # 竖屏顶栏两行：第一行 主机名 + IP（右对齐），第二行 绿点 + 已连接，互不重叠
        Draw-Text $g $m.hostname $pHost $brText 10 1 130 24
        Draw-Text $g ("{0}:{1}" -f $NasHost, $NasPort) $pLabelBig2 $brDim 140 5 168 18 "Far"
        $connTxt = '已连接'
        $connW = [int][Math]::Ceiling($g.MeasureString($connTxt, $pTinyMid).Width)
        $connX = 306 - $connW
        $g.FillEllipse($brGreen, ($connX - 12), 29, 6, 6)
        Draw-Text $g $connTxt $pTinyMid $brDim $connX 25 $connW 14 "Far"
        return
    }
            Draw-Text $g $m.hostname $fHost $brText 12 2 150 24
            Draw-Text $g ("{0}:{1}" -f $NasHost, $NasPort) $pLabelBig2 $brDim 154 4 190 22
            # 绿点紧贴「已连接」文字左侧：先量文字宽度，再按右边界反推位置
            $connTxt = '已连接'
            $connW = [int][Math]::Ceiling($g.MeasureString($connTxt, $pLabelBig2).Width)
            $connX = 468 - $connW
            $g.FillEllipse($brGreen, ($connX - 12), 12, 7, 7)
            Draw-Text $g $connTxt $pLabelBig2 $brDim $connX 4 $connW 22 "Far"
}

function Draw-RingItem($g, [string]$kind, [float]$x, [float]$y, [float]$w, [float]$h, $cpu, $mem, $gpu) {
    # 深色主题：只留标题 + 环（横竖屏都走简化版式）
    $plain = $true   # 本主题就是单列卡片布局
    $uTitle = if ($isPortrait) { if ($h -ge 92) { $pTitleBig } else { $pTitleMid } } else { $pTitle }
    $uRing  = if ($isPortrait) { if ($h -ge 92) { $pRingBig } else { $pRingMid } } else { $pRing }
    $uTemp  = if ($isPortrait) { if ($h -ge 92) { $pTempBig2 } else { $pTempMid } } else { $pTemp }
    $uTiny  = if ($isPortrait) { if ($h -ge 92) { $pTinyBig } else { $pTinyMid } } else { $pTiny }
    $uLabel = if ($isPortrait) { if ($h -ge 92) { $pLabelBig2 } else { $pLabelMid } } else { $pLabel }
    Draw-Card $g $x $y $w $h
    $wide = (($w / $h) -ge 1.5)
    $usage = 0.0; $title = ''; $sub = ''; $temp = $null
    switch ($kind) {
        'cpu' {
            $usage = if ($null -ne $cpu.usage) { [double]$cpu.usage } else { 0 }
            $title = 'CPU'
            if ($null -ne $cpu.temp) { $temp = [int]$cpu.temp }
        }
        'memory' {
            $usage = if ($null -ne $mem.usage) { [double]$mem.usage } else { 0 }
            $title = '内存'
            if ($null -ne $mem.total) { $sub = (Fmt-GB $mem.total) }
        }
        'gpu' {
            $usage = if ($gpu -and $null -ne $gpu.utilization) { [double]$gpu.utilization } else { 0 }
            $title = if ($gpu -and $gpu.name) { [string]$gpu.name } else { '显卡' }
            if ($title.Length -gt 10) { $title = $title.Substring(0, 10) }
            if ($gpu -and $null -ne $gpu.temp) { $temp = [int]$gpu.temp }
        }
    }

    if ($plain) {
        $cy = $y + $h / 2
        $pctText = if ($usage -lt 0.05) { '0%' }
            elseif ($usage -ge 9.95) { "{0:N0}%" -f $usage }
            else { "{0:N1}%" -f $usage }
        if ($wide) {
            if ($kind -eq 'cpu' -or $kind -eq 'gpu') {
                # 名称 + 使用率环 + 温度环（环尺寸与内存卡一致）
                Draw-Text $g $title $uTitle $brTitle ($x + 14) ($y + 10) ($w - 170) 28
                $r2 = 30
                $cx2 = $x + $w - 16 - $r2
                $cx1 = $cx2 - (2 * $r2) - 14
                Draw-Ring $g $cx1 $cy $r2 $usage (UsageBrush $usage) 8
                Draw-Text $g $pctText $pRingMid $brText ($cx1 - $r2) ($cy - 13) ($r2 * 2) 20 "Center"
                Draw-Text $g '使用率' $pTinyMid $brDim ($cx1 - $r2) ($cy + 5) ($r2 * 2) 12 "Center"
                Draw-Ring $g $cx2 $cy $r2 $(if ($null -ne $temp) { [double]$temp } else { 0 }) (TempBrush $temp) 8
                if ($null -ne $temp) {
                    Draw-Text $g ("{0}°" -f $temp) $pRingMid $brText ($cx2 - $r2) ($cy - 13) ($r2 * 2) 20 "Center"
                }
                Draw-Text $g '温度' $pTinyMid $brDim ($cx2 - $r2) ($cy + 5) ($r2 * 2) 12 "Center"
                return
            }
            # 内存：数值写在名称下方，右侧单环
            Draw-Text $g $title $uTitle $brTitle ($x + 14) ($y + 12) ($w - 170) 24
            $line = ''
            if ($kind -eq 'memory' -and $null -ne $mem.used -and $null -ne $mem.total) {
                $line = "{0} / {1}" -f (Fmt-GBShort $mem.used), (Fmt-GBShort $mem.total)
            } elseif ($sub) { $line = $sub }
            if ($line) { Draw-Text $g $line $pLabelMid $brDim ($x + 14) ($y + 38) ($w - 170) 18 }
            $r2 = 30
            $cx = $x + $w - 16 - $r2
            Draw-Ring $g $cx $cy $r2 $usage (UsageBrush $usage) 8
            Draw-Text $g $pctText $pRingMid $brText ($cx - $r2) ($cy - 13) ($r2 * 2) 20 "Center"
            Draw-Text $g '使用率' $pTinyMid $brDim ($cx - $r2) ($cy + 5) ($r2 * 2) 12 "Center"
            return
        }
        # 横屏小卡片：名称在上，使用率环居中，温度右上角
        if ($kind -eq 'cpu' -or $kind -eq 'gpu') {
            Draw-Text $g $title $pTitleMid $brTitle ($x + 10) ($y + 6) ($w - 62) 22
            if ($null -ne $temp) {
                Draw-Text $g ("{0}°" -f $temp) $pTempMid (TempBrush $temp) ($x + 60) ($y + 6) ($w - 70) 22 "Far"
            }
            $r2 = 40
            $cx = $x + $w / 2
            $cy2 = $y + $h / 2 + 14
            Draw-Ring $g $cx $cy2 $r2 $usage (UsageBrush $usage) 8
            Draw-Text $g $pctText $pRingBig $brText ($cx - $r2) ($cy2 - 16) ($r2 * 2) 22 "Center"
            Draw-Text $g '使用率' $pTinyMid $brDim ($cx - $r2) ($cy2 + 8) ($r2 * 2) 14 "Center"
            return
        }
        Draw-Text $g $title $pTitleMid $brTitle ($x + 10) ($y + 6) ($w - 20) 22
        $line = ''
        if ($kind -eq 'memory' -and $null -ne $mem.used -and $null -ne $mem.total) {
            $line = "{0} / {1}" -f (Fmt-GBShort $mem.used), (Fmt-GBShort $mem.total)
        } elseif ($sub) { $line = $sub }
        if ($line) { Draw-Text $g $line $pLabelMid $brDim ($x + 10) ($y + 6) ($w - 20) 22 "Far" }
        $r2 = 40
        $cx = $x + $w / 2
        $cy2 = $y + $h / 2 + 14
        Draw-Ring $g $cx $cy2 $r2 $usage (UsageBrush $usage) 8
        Draw-Text $g $pctText $pRingBig $brText ($cx - $r2) ($cy2 - 16) ($r2 * 2) 22 "Center"
        Draw-Text $g '使用率' $pTinyMid $brDim ($cx - $r2) ($cy2 + 8) ($r2 * 2) 14 "Center"
        return
    }

    if ($wide) {
        if ($isPortrait) { $r = [Math]::Min(34, [Math]::Floor(($h - 12) / 2)) }
        else { $r = [Math]::Min(30, [Math]::Floor(($h - 16) / 2)) }
        $cx = $x + $w - $r - 14; $cy = $y + $h / 2
        $head = $title
        if ($null -ne $temp) { $head = "{0}  {1}°" -f $title, $temp }
        elseif ($sub) { $head = "{0}  {1}" -f $title, $sub }
        $tw = $w - (2 * $r) - 40
        if ($isPortrait) {
            if ($h -ge 92) { $rowH = 18; $rowY = $y + 22; $headH = 24 }
            else { $rowH = 15; $rowY = $y + 20; $headH = 22 }
        } else { $rowH = 12; $rowY = $y + 28; $headH = 24 }
        if ($null -ne $temp) {
            # 温度用独立颜色，和胶囊卡片一致
            Draw-Text $g $title $uTitle $brTitle ($x + 12) ($y + 4) $tw $headH
            $tx = $x + 12 + $g.MeasureString($title, $uTitle).Width - 2
            Draw-Text $g ("{0}°" -f $temp) $uTemp (TempBrush $temp) $tx ($y + 4) 70 $headH
        } else {
            Draw-Text $g $head $uTitle $brTitle ($x + 12) ($y + 4) $tw $headH
        }
        switch ($kind) {
            'cpu' {
                if (-not $plain) {
                    Draw-Text $g '负载 1/5/15' $uTiny $brDim ($x + 12) $rowY $tw $rowH
                    if ($null -ne $cpu.load1) {
                        $l = "{0:N2} / {1:N2} / {2:N2}" -f [double]$cpu.load1, [double]$cpu.load5, [double]$cpu.load15
                        Draw-Text $g $l $uTiny $brText ($x + 12) ($rowY + $rowH) $tw $rowH
                    }
                    if ($null -ne $cpu.load30 -and $h -ge 76) {
                        Draw-Text $g ("30 分钟 {0:N2}" -f [double]$cpu.load30) $uTiny $brDim ($x + 12) ($rowY + 2 * $rowH) $tw $rowH
                    }
                }
            }
            'memory' {
                if (-not $plain) {
                    if ($null -ne $mem.used) { Draw-Text $g ('已用 ' + (Fmt-GB $mem.used)) $uTiny $brDim ($x + 12) $rowY $tw $rowH }
                    if ($null -ne $mem.cache) { Draw-Text $g ('缓存 ' + (Fmt-GB $mem.cache)) $uTiny $brDim ($x + 12) ($rowY + $rowH) $tw $rowH }
                }
            }
        }
    } else {
        $r = [Math]::Min(34, [Math]::Min(($h - 70) / 2, ($w - 40) / 2))
        $cx = $x + $w / 2; $cy = $y + $h / 2
        Draw-Text $g $title $uTitle $brTitle ($x + 12) ($y + 8) ($w - 60) 18
        if ($null -ne $temp) {
            Draw-Text $g ("{0}°" -f $temp) $uTemp (TempBrush $temp) ($x + 12) ($y + 8) ($w - 24) 16 "Far"
        } elseif ($sub) {
            Draw-Text $g $sub $uLabel $brDim ($x + 12) ($y + 8) ($w - 24) 16 "Far"
        }
        $detail = ''
        switch ($kind) {
            'cpu' { if (-not $plain -and $null -ne $cpu.load1) { $detail = "负载 {0:N2} / {1:N2} / {2:N2}" -f [double]$cpu.load1, [double]$cpu.load5, [double]$cpu.load15 } }
            'memory' { if (-not $plain -and $null -ne $mem.used) { $detail = '已用 ' + (Fmt-GB $mem.used) } }
        }
        if ($detail) { Draw-Text $g $detail $uTiny $brDim ($x + 8) ($y + $h - 20) ($w - 16) 14 "Center" }
    }

    $stroke = if ($isPortrait) { 8 } else { 7 }
    Draw-Ring $g $cx $cy $r $usage (UsageBrush $usage) $stroke
    $itw = [Math]::Max(52, 2 * $r - 10)
    # 10% 以上省小数位，保证 20px 字号能在环内完整显示；取不到数据时直接显示 0%
    $pct = if ($usage -lt 0.05) { '0%' }
        elseif ($usage -ge 9.95) { "{0:N0}%" -f $usage }
        else { "{0:N1}%" -f $usage }
    Draw-Text $g $pct $uRing $brText ($cx - $itw / 2) ($cy - 20) $itw 22 "Center"
    Draw-Text $g '使用率' $uTiny $brDim ($cx - $itw / 2) ($cy + 2) $itw 14 "Center"
}


function Draw-ChartItem($g, [string]$kind, [float]$x, [float]$y, [float]$w, [float]$h, $net, $disk) {
    # 深色主题：不画曲线，只显示文字速率
    $plain = $true   # 本主题就是单列卡片布局
    $uTitle = if ($isPortrait) { if ($h -ge 92) { $pTitleBig } else { $pTitleMid } }
        elseif ($plain) { $pTitleMid } else { $pTitle }
    $uLabel = if ($isPortrait) { if ($h -ge 92) { $pLabelBig2 } else { $pLabelMid } } else { $pLabel }
    $uVal   = if ($isPortrait) { if ($h -ge 92) { $pValBig } else { $pValMid } } else { $pVal }
    Draw-Card $g $x $y $w $h
    $title = if ($kind -eq 'network') { '网络' } else { '硬盘读写' }
    $titleH = if ($isPortrait) { if ($h -ge 92) { 26 } else { 22 } } elseif ($plain) { 26 } else { 16 }
    $titleW = if ($isPortrait) { 120 } else { 110 }
    Draw-Text $g $title $uTitle $brTitle ($x + 12) ($y + 2) $titleW $titleH
    $right = ''
    if ($kind -eq 'network' -and $net) {
        $right = if ($null -ne $net.speed_mbps) { "{0} Mbps" -f [int]$net.speed_mbps } else { $net.interface }
    } elseif ($kind -eq 'disk' -and $disk) {
        $right = [System.IO.Path]::GetFileName($disk.device)
    }
    if ($right) {
        $rightFont = if ($plain) { $pLabelBig2 } else { $uLabel }
        Draw-Text $g $right $rightFont $brDim ($x + 12) ($y + 2) ($w - 24) $titleH "Far"
    }

    $v1 = ''; $v2 = ''; $b1 = $brPurple; $b2 = $brOrange
    if ($kind -eq 'network') {
        $v1 = '收 ' + (Fmt-Rate $(if ($net) { $net.rx_bytes_per_sec } else { $null }))
        $v2 = '发 ' + (Fmt-Rate $(if ($net) { $net.tx_bytes_per_sec } else { $null }))
    } else {
        $v1 = '读 ' + (Fmt-Rate $(if ($disk) { $disk.read_bytes_per_sec } else { $null })); $b1 = $brBlue
        $v2 = '写 ' + (Fmt-Rate $(if ($disk) { $disk.write_bytes_per_sec } else { $null })); $b2 = $brGreen
    }

    if ($plain) {
        if (($w / $h) -ge 1.5) {
            # 宽卡：收/发、读/写 横向一行；横屏时垂直居中，避免卡片下方留大片空白
            # 行高给足 26px：中文回退字体行高比字号大，盒子太矮会把字头裁掉
            $valY = if ($isPortrait) { $y + 39 } else { $y + [Math]::Floor($h / 2) + 3 }
            Draw-Text $g $v1 $pValMid $b1 ($x + 12) $valY (($w - 24) / 2) 26
            Draw-Text $g $v2 $pValMid $b2 ($x + 12) $valY ($w - 24) 26 "Far"
        } else {
            # 横屏小卡：两行文字居中
            Draw-Text $g $v1 $pValMid $b1 ($x + 10) ($y + 45) ($w - 20) 26 "Center"
            Draw-Text $g $v2 $pValMid $b2 ($x + 10) ($y + 75) ($w - 20) 26 "Center"
        }
        return
    }

    $sparkY = if ($isPortrait) { if ($h -ge 92) { $y + 28 } else { $y + 25 } } else { $y + 24 }
    $chartH = if ($isPortrait) { if ($h -ge 92) { [Math]::Max(14, $h - 62) } else { [Math]::Max(14, $h - 59) } } else { [Math]::Max(14, $h - 56) }
    if ($kind -eq 'network') {
        Draw-Spark $g ($x + 12) $sparkY ($w - 24) $chartH $histRx $brPurple $histTx $brOrange
    } else {
        Draw-Spark $g ($x + 12) $sparkY ($w - 24) $chartH $histRead $brBlue $histWrite $brGreen
    }

    $valH = if ($isPortrait) { if ($h -ge 92) { 22 } else { 19 } } else { 18 }
    $valBottom = if ($isPortrait) { if ($h -ge 92) { 28 } else { 26 } } else { 26 }
    if ($w -ge 200) {
        Draw-Text $g $v1 $uVal $b1 ($x + 12) ($y + $h - $valBottom) (($w - 24) / 2) $valH
        Draw-Text $g $v2 $uVal $b2 ($x + 12) ($y + $h - $valBottom) ($w - 24) $valH "Far"
    } else {
        Draw-Text $g $v1 $uVal $b1 ($x + 12) ($y + $h - 44) ($w - 24) $valH
        Draw-Text $g $v2 $uVal $b2 ($x + 12) ($y + $h - 23) ($w - 24) $valH
    }
}


function Render-Theme($m) {
    $bmp = New-Object System.Drawing.Bitmap $W, $H
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
    Draw-Background $g

    $cpu  = $m.cpu
    $mem  = $m.memory
    $net  = @($m.network) | Select-Object -First 1
    $disk = Pick-Disk $m
    $gpu  = @($m.gpus) | Select-Object -First 1

    Draw-TopBar $g $m

    $items = Get-EnabledItems
    $n = $items.Count
    if ($n -eq 0) {
        Draw-Text $g '未选择显示项目' $pTitle $brDim 0 ($H / 2 - 10) $W 20 "Center"
    } else {
        $cols = if ($isPortrait) { 1 } else { [Math]::Min(3, $n) }
        $rows = [Math]::Ceiling($n / $cols)
        $top = 40; $bottom = if ($isPortrait) { 14 } else { 8 }; $side = 10; $gap = 6
        $ch = [Math]::Floor(($H - $top - $bottom - ($rows - 1) * $gap) / $rows)
        for ($i = 0; $i -lt $n; $i++) {
            $r = [Math]::Floor($i / $cols)
            $c = $i % $cols
            # 每行按该行实际卡片数均分宽度：最后一行不满时拉宽填满，右侧不留空白
            $inRow = [Math]::Min($cols, $n - $r * $cols)
            $cw = [Math]::Floor(($W - $side * 2 - ($inRow - 1) * $gap) / $inRow)
            $x = $side + $c * ($cw + $gap)
            $y = $top + $r * ($ch + $gap)
            $kind = $items[$i]
            if ($kind -eq 'network' -or $kind -eq 'disk') {
                Draw-ChartItem $g $kind $x $y $cw $ch $net $disk
            } else {
                Draw-RingItem $g $kind $x $y $cw $ch $cpu $mem $gpu
            }
        }
    }

    $g.Dispose()
    return $bmp
}
