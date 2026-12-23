param(
  [Parameter(Mandatory = $true)]
  [ValidateNotNullOrEmpty()]
  [string]$Root
)
$ErrorActionPreference = 'Stop'
$Root = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Root)
. "$PSScriptRoot\fontinfo.ps1"
$u = Join-Path $Root 'upstream'
$rel = Join-Path $Root 'release'
$gf = 'https://raw.githubusercontent.com/google/fonts/4662aa00aa3cbe69de11428b65ead922c2ab9683/ofl'
$ofl = 'SIL Open Font License 1.1 (OFL-1.1)'
if (Test-Path $rel) { Remove-Item -Recurse -Force $rel }
New-Item -ItemType Directory -Force "$rel\LICENSES" | Out-Null

$faces = @(
  [ordered]@{ id='noto-sans-sc'; name='Noto Sans SC'; src="$u\NotoSansSC\NotoSansSC[wght].ttf"; file='NotoSansSC-VF.ttf'
    url="$gf/notosanssc/NotoSansSC%5Bwght%5D.ttf"; archive=$null; lic="$u\NotoSansSC\OFL.txt"; licUrl="$gf/notosanssc/OFL.txt"; licName='NotoSansSC-OFL.txt'
    classes=@('hei','cjk','sans'); roles=@('ui','reading') }
  [ordered]@{ id='noto-serif-sc'; name='Noto Serif SC'; src="$u\NotoSerifSC\NotoSerifSC[wght].ttf"; file='NotoSerifSC-VF.ttf'
    url="$gf/notoserifsc/NotoSerifSC%5Bwght%5D.ttf"; archive=$null; lic="$u\NotoSerifSC\OFL.txt"; licUrl="$gf/notoserifsc/OFL.txt"; licName='NotoSerifSC-OFL.txt'
    classes=@('song','cjk','serif'); roles=@('reading') }
  [ordered]@{ id='lxgw-wenkai-screen'; name='LXGW WenKai Screen'; src="$u\LXGWWenKaiScreen\LXGWWenKaiScreen.ttf"; file='LXGWWenKaiScreen-Regular.ttf'
    url='https://github.com/lxgw/LxgwWenKai-Screen/releases/download/v1.530/LXGWWenKaiScreen.ttf'; archive=$null
    lic="$u\LXGWWenKaiScreen\OFL.txt"; licUrl='https://raw.githubusercontent.com/lxgw/LxgwWenKai-Screen/v1.530/OFL.txt'; licName='LXGWWenKaiScreen-OFL.txt'
    classes=@('kai','cjk'); roles=@('reading') }
  [ordered]@{ id='literata'; name='Literata'; src="$u\Literata\Literata[opsz,wght].ttf"; file='Literata-VF.ttf'
    url="$gf/literata/Literata%5Bopsz%2Cwght%5D.ttf"; archive=$null; lic="$u\Literata\OFL.txt"; licUrl="$gf/literata/OFL.txt"; licName='Literata-OFL.txt'
    classes=@('latin-serif'); roles=@('reading') }
  [ordered]@{ id='literata-italic'; name='Literata Italic'; src="$u\Literata\Literata-Italic[opsz,wght].ttf"; file='Literata-Italic-VF.ttf'
    url="$gf/literata/Literata-Italic%5Bopsz%2Cwght%5D.ttf"; archive=$null; lic="$u\Literata\OFL.txt"; licUrl="$gf/literata/OFL.txt"; licName='Literata-OFL.txt'
    classes=@('latin-serif'); roles=@('reading') }
  [ordered]@{ id='maple-mono-cn'; name='Maple Mono CN'; src="$u\MapleMonoCN\extracted\MapleMono-CN-Regular.ttf"; file='MapleMonoCN-Regular.ttf'
    url='https://github.com/subframe7536/maple-font/releases/download/v7.9/MapleMono-CN.zip#MapleMono-CN-Regular.ttf'
    archive='https://github.com/subframe7536/maple-font/releases/download/v7.9/MapleMono-CN.zip'
    lic="$u\MapleMonoCN\OFL.txt"; licUrl='https://raw.githubusercontent.com/subframe7536/maple-font/v7.9/OFL.txt'; licName='MapleMonoCN-OFL.txt'
    classes=@('mono','cjk'); roles=@('code') }
  [ordered]@{ id='maple-mono-cn-italic'; name='Maple Mono CN Italic'; src="$u\MapleMonoCN\extracted\MapleMono-CN-Italic.ttf"; file='MapleMonoCN-Italic.ttf'
    url='https://github.com/subframe7536/maple-font/releases/download/v7.9/MapleMono-CN.zip#MapleMono-CN-Italic.ttf'
    archive='https://github.com/subframe7536/maple-font/releases/download/v7.9/MapleMono-CN.zip'
    lic="$u\MapleMonoCN\OFL.txt"; licUrl='https://raw.githubusercontent.com/subframe7536/maple-font/v7.9/OFL.txt'; licName='MapleMonoCN-OFL.txt'
    classes=@('mono','cjk'); roles=@('code') }
)

$entries = @()
foreach ($f in $faces) {
  $dst = Join-Path $rel $f.file
  Copy-Item -LiteralPath $f.src -Destination $dst
  Copy-Item -LiteralPath $f.lic -Destination (Join-Path "$rel\LICENSES" $f.licName) -Force
  $info = Read-FontInfo $dst
  $fam = if ($info.typoFamily) { $info.typoFamily } else { $info.family }
  $w = $info.axes | Where-Object tag -eq 'wght'
  $weights = if ($w) { [ordered]@{ min = [int]$w.min; max = [int]$w.max; default = [int]$w.default } } else { [ordered]@{ min = $info.weightClass; max = $info.weightClass; default = $info.weightClass } }
  $ver = ($info.version -replace '^Version\s+', '') -replace ';.*$', ''
  $e = [ordered]@{
    id = $f.id; name = $f.name; family = $fam; file = $f.file
    size = (Get-Item -LiteralPath $dst).Length
    sha256 = (Get-FileHash -LiteralPath $dst -Algorithm SHA256).Hash.ToLower()
    licence = $ofl; licenceFile = "LICENSES/$($f.licName)"; licenceUrl = $f.licUrl
    upstream = $f.url; version = $ver
    classes = $f.classes; roles = $f.roles
    weights = $weights; italic = $info.italic; variable = [bool]$info.axes.Count
    axes = @($info.axes | ForEach-Object { [ordered]@{ tag = $_.tag; min = $_.min; max = $_.max; default = $_.default } })
  }
  if ($f.archive) { $e.upstreamArchive = $f.archive }
  $entries += $e
}
$manifest = [ordered]@{ schema = 1; tag = 'fonts-v1'; repo = 'Zhihua-Lee/marklore'; generated = '2026-12-05'; fonts = $entries }
$json = $manifest | ConvertTo-Json -Depth 8
$utf8 = New-Object System.Text.UTF8Encoding($false)
[IO.File]::WriteAllText("$rel\fonts.json", ($json -replace "`r`n", "`n") + "`n", $utf8)

$lines = @()
$files = @($entries | ForEach-Object { $_.file }) + 'fonts.json' + @(Get-ChildItem "$rel\LICENSES" | Sort-Object Name | ForEach-Object { "LICENSES/$($_.Name)" })
foreach ($p in $files) { $lines += '{0}  {1}' -f (Get-FileHash -LiteralPath (Join-Path $rel $p) -Algorithm SHA256).Hash.ToLower(), $p }
[IO.File]::WriteAllText("$rel\SHA256SUMS", ($lines -join "`n") + "`n", $utf8)
$entries | ForEach-Object { '{0,-30} {1,10} {2} {3} [{4}] w{5}-{6} it={7}' -f $_.file, $_.size, $_.sha256.Substring(0,12), $_.version, $_.family, $_.weights.min, $_.weights.max, $_.italic }
