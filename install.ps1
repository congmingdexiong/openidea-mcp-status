# One-line install:
#   irm https://raw.githubusercontent.com/congmingdexiong/openidea-mcp-status/main/install.ps1 | iex
$ErrorActionPreference = "Stop"

$repo   = "https://github.com/congmingdexiong/openidea-mcp-status.git"
$target = Join-Path $env:USERPROFILE ".config\openidea\plugins\mcp-status"
$links  = Join-Path $env:APPDATA "ai.l0ng.openidea\plugins\links.json"
$linkPath = $target.Replace('\', '/')

Write-Host "MCP Status 插件安装" -ForegroundColor Cyan

if (Test-Path (Join-Path $target "plugin.toml")) {
    Write-Host "已存在插件目录，执行 git pull 更新..." -ForegroundColor Yellow
    git -C $target pull --ff-only
} else {
    New-Item -ItemType Directory -Force -Path (Split-Path $target) | Out-Null
    git clone $repo $target
}

$paths = @()
if (Test-Path $links) {
    try {
        $json = Get-Content $links -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($json.paths) { $paths = @($json.paths) }
    } catch {
        Write-Host "links.json 格式异常，将重建：$_" -ForegroundColor Yellow
    }
}
if ($paths -notcontains $linkPath) {
    $paths += $linkPath
}
$out = [ordered]@{ paths = @($paths) } | ConvertTo-Json -Depth 3
New-Item -ItemType Directory -Force -Path (Split-Path $links) | Out-Null
[System.IO.File]::WriteAllText($links, $out, (New-Object System.Text.UTF8Encoding($false)))

Write-Host ""
Write-Host "安装完成：$linkPath" -ForegroundColor Green
Write-Host "请重启 OpenIDEA，打开右侧栏「MCP 状态」面板，并按提示允许 process:opencode 与 project.read 权限。" -ForegroundColor Green
