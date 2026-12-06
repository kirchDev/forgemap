function FORGEMAP_WRAPPER {
    $binary = (Get-Command forgemap -CommandType Application | Select-Object -First 1).Source
    foreach ($option in $args) {
        if ($option -eq '--') { break }
        if ($option -eq '--format' -or $option -like '--format=*') {
            & $binary @args
            return
        }
    }
    if ($args[0] -eq 'cd') {
        if ($args.Count -eq 1) {
            $target = & $binary pick --worktrees
        } else {
            $target = & $binary path --cloned $args[1]
        }
    } elseif ($args[0] -in 'wt','worktree' -and !($args | Where-Object { $_ -in 'add','remove','-h','--help' })) {
        $target = & $binary @args
    } elseif ($args[0] -eq 'clone') {
        $target = & $binary @args
        $path = $target -join [Environment]::NewLine
        if ($LASTEXITCODE -ne 0 -or !$path -or
            ![System.IO.Path]::IsPathRooted($path) -or
            !(Test-Path -LiteralPath (Join-Path $path '.git'))) {
            $target
            return
        }
    } else {
        & $binary @args
        return
    }
    if ($LASTEXITCODE -eq 0 -and $target) {
        Set-Location -LiteralPath ($target -join [Environment]::NewLine)
    }
}
