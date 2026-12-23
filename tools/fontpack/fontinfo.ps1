function Get-U16([byte[]]$b, [int]$o) { return (([int]$b[$o]) -shl 8) -bor ([int]$b[$o+1]) }
function Get-I16([byte[]]$b, [int]$o) { $v = Get-U16 $b $o; if ($v -ge 0x8000) { $v -= 0x10000 }; return $v }
function Get-U32([byte[]]$b, [int]$o) { return [uint32](([uint32]$b[$o] -shl 24) -bor ([uint32]$b[$o+1] -shl 16) -bor ([uint32]$b[$o+2] -shl 8) -bor [uint32]$b[$o+3]) }
function Get-Fixed([byte[]]$b, [int]$o) { $v = [int64](Get-U32 $b $o); if ($v -ge [int64]2147483648) { $v -= [int64]4294967296 }; return [math]::Round($v / 65536.0, 3) }

function Read-FontInfo([string]$path) {
  $path = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($path)
  $b = [System.IO.File]::ReadAllBytes($path)
  $sfnt = Get-U32 $b 0
  if ($sfnt -ne 0x00010000 -and $sfnt -ne 0x4F54544F) { throw "not a TTF/OTF: $path (0x{0:X8})" -f $sfnt }
  $numTables = Get-U16 $b 4
  $tables = @{}
  for ($i = 0; $i -lt $numTables; $i++) {
    $r = 12 + 16 * $i
    $tag = [System.Text.Encoding]::ASCII.GetString($b, $r, 4)
    $tables[$tag] = @{ off = [int](Get-U32 $b ($r + 8)); len = [int](Get-U32 $b ($r + 12)) }
  }
  foreach ($req in 'name','head','OS/2','cmap') { if (-not $tables.ContainsKey($req)) { throw "missing table $req in $path" } }
  # name table: prefer Windows Unicode English (3,1,0x409)
  $n = $tables['name'].off
  $count = Get-U16 $b ($n + 2); $strOff = $n + (Get-U16 $b ($n + 4))
  $names = @{}
  for ($i = 0; $i -lt $count; $i++) {
    $r = $n + 6 + 12 * $i
    $platId = Get-U16 $b $r; $eid = Get-U16 $b ($r+2); $lid = Get-U16 $b ($r+4); $nid = Get-U16 $b ($r+6)
    $len = Get-U16 $b ($r+8); $off = Get-U16 $b ($r+10)
    if ($platId -eq 3 -and ($eid -eq 1 -or $eid -eq 10) -and $lid -eq 0x409) {
      $names[$nid] = [System.Text.Encoding]::BigEndianUnicode.GetString($b, $strOff + $off, $len)
    }
  }
  $os2 = $tables['OS/2'].off
  $weightClass = Get-U16 $b ($os2 + 4)
  $fsSelection = Get-U16 $b ($os2 + 62)
  $head = $tables['head'].off
  $fontRevision = Get-Fixed $b ($head + 4)
  $macStyle = Get-U16 $b ($head + 44)
  $axes = @()
  if ($tables.ContainsKey('fvar')) {
    $f = $tables['fvar'].off
    $axesOff = Get-U16 $b ($f + 4); $axisCount = Get-U16 $b ($f + 8); $axisSize = Get-U16 $b ($f + 10)
    for ($i = 0; $i -lt $axisCount; $i++) {
      $r = $f + $axesOff + $axisSize * $i
      $axes += [pscustomobject]@{
        tag = [System.Text.Encoding]::ASCII.GetString($b, $r, 4)
        min = Get-Fixed $b ($r + 4); default = Get-Fixed $b ($r + 8); max = Get-Fixed $b ($r + 12)
      }
    }
  }
  # cmap: count a few probe characters in the best Unicode subtable (format 4 or 12)
  $c = $tables['cmap'].off
  $nsub = Get-U16 $b ($c + 2)
  $sub12 = $null; $sub4 = $null
  for ($i = 0; $i -lt $nsub; $i++) {
    $r = $c + 4 + 8 * $i
    $platId = Get-U16 $b $r; $eid = Get-U16 $b ($r+2); $so = $c + [int](Get-U32 $b ($r+4))
    $fmt = Get-U16 $b $so
    if ($fmt -eq 12 -and $platId -eq 3 -and $eid -eq 10) { $sub12 = $so }
    elseif ($fmt -eq 4 -and $platId -eq 3 -and $eid -eq 1) { $sub4 = $so }
  }
  $mapped = 0
  if ($sub12) {
    $ng = [int](Get-U32 $b ($sub12 + 12))
    for ($i = 0; $i -lt $ng; $i++) { $r = $sub12 + 16 + 12 * $i; $mapped += [int64](Get-U32 $b ($r+4)) - [int64](Get-U32 $b $r) + 1 }
  } elseif ($sub4) {
    $segX2 = Get-U16 $b ($sub4 + 6)
    for ($i = 0; $i -lt $segX2 / 2; $i++) {
      $end = Get-U16 $b ($sub4 + 14 + 2*$i); $start = Get-U16 $b ($sub4 + 16 + $segX2 + 2*$i)
      if ($end -ne 0xFFFF) { $mapped += $end - $start + 1 }
    }
  }
  [pscustomobject]@{
    family = $names[1]; subfamily = $names[2]; fullName = $names[4]; version = $names[5]
    typoFamily = $names[16]; typoSubfamily = $names[17]; postscript = $names[6]
    fontRevision = $fontRevision; weightClass = $weightClass
    italic = [bool](($fsSelection -band 1) -or ($macStyle -band 2))
    axes = $axes; cmapCodepoints = $mapped
    glyphs = if ($tables.ContainsKey('maxp')) { Get-U16 $b ($tables['maxp'].off + 4) } else { $null }
  }
}
