function FORGEMAP_WRAPPER {
    $binary = (Get-Command forgemap -CommandType Application | Select-Object -First 1).Source
    foreach ($option in $args) {
        if ($option -eq '--') { break }
        if ($option -eq '--format' -or $option -like '--format=*') {
            & $binary @args
            return
        }
    }
    # Windows would read the UTF-8 paths in the code page of the console.
    $encoding = $null
    if ([Environment]::OSVersion.Platform -eq 'Win32NT') {
        try {
            $previous = [Console]::OutputEncoding
            [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
            $encoding = $previous
        } catch { }
    }
    try {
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
    } finally {
        if ($encoding) { [Console]::OutputEncoding = $encoding }
    }
    # A missing root makes the search exit 1, but the other roots can have a match.
    if ($target -and ($LASTEXITCODE -eq 0 -or $args[0] -eq 'cd')) {
        Set-Location -LiteralPath ($target -join [Environment]::NewLine)
    }
}
