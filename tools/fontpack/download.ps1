param(
  [Parameter(Mandatory = $true)]
  [ValidateNotNullOrEmpty()]
  [string]$Root
)
$ErrorActionPreference = 'Stop'
$Root = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Root)
$root = Join-Path $Root 'upstream'
$gf = 'https://raw.githubusercontent.com/google/fonts/4662aa00aa3cbe69de11428b65ead922c2ab9683/ofl'
$items = @(
  @('NotoSansSC',  "$gf/notosanssc/NotoSansSC%5Bwght%5D.ttf", 'NotoSansSC[wght].ttf'),
  @('NotoSansSC',  "$gf/notosanssc/OFL.txt", 'OFL.txt'),
  @('NotoSansSC',  "$gf/notosanssc/METADATA.pb", 'METADATA.pb'),
  @('NotoSansSC',  "$gf/notosanssc/upstream_info.md", 'upstream_info.md'),
  @('NotoSerifSC', "$gf/notoserifsc/NotoSerifSC%5Bwght%5D.ttf", 'NotoSerifSC[wght].ttf'),
  @('NotoSerifSC', "$gf/notoserifsc/OFL.txt", 'OFL.txt'),
  @('NotoSerifSC', "$gf/notoserifsc/METADATA.pb", 'METADATA.pb'),
  @('NotoSerifSC', "$gf/notoserifsc/upstream_info.md", 'upstream_info.md'),
  @('Literata',    "$gf/literata/Literata%5Bopsz%2Cwght%5D.ttf", 'Literata[opsz,wght].ttf'),
  @('Literata',    "$gf/literata/Literata-Italic%5Bopsz%2Cwght%5D.ttf", 'Literata-Italic[opsz,wght].ttf'),
  @('Literata',    "$gf/literata/OFL.txt", 'OFL.txt'),
  @('Literata',    "$gf/literata/METADATA.pb", 'METADATA.pb'),
  @('Literata',    "$gf/literata/upstream_info.md", 'upstream_info.md'),
  @('LXGWWenKaiScreen', 'https://github.com/lxgw/LxgwWenKai-Screen/releases/download/v1.530/LXGWWenKaiScreen.ttf', 'LXGWWenKaiScreen.ttf'),
  @('LXGWWenKaiScreen', 'https://raw.githubusercontent.com/lxgw/LxgwWenKai-Screen/v1.530/OFL.txt', 'OFL.txt'),
  @('MapleMonoCN', 'https://github.com/subframe7536/maple-font/releases/download/v7.9/MapleMono-CN.zip', 'MapleMono-CN.zip'),
  @('MapleMonoCN', 'https://github.com/subframe7536/maple-font/releases/download/v7.9/MapleMono-CN.sha256', 'MapleMono-CN.sha256'),
  @('MapleMonoCN', 'https://raw.githubusercontent.com/subframe7536/maple-font/v7.9/OFL.txt', 'OFL.txt')
)
foreach ($i in $items) {
  $dir = Join-Path $root $i[0]
  New-Item -ItemType Directory -Force $dir | Out-Null
  $out = Join-Path $dir $i[2]
  & curl.exe -sSfL --retry 3 -o $out $i[1]
  if ($LASTEXITCODE -ne 0) { throw "download failed: $($i[1])" }
  "{0,-12} {1,12} {2}" -f $i[0], (Get-Item -LiteralPath $out).Length, $i[2]
}
