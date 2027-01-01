function FORGEMAP_WRAPPER {
    $binary = (Get-Command forgemap -CommandType Application | Select-Object -First 1).Source
    foreach ($option in $args) {
        if ($option -eq '--') { break }
        if ($option -eq '--json' -or $option -eq '--format' -or $option -like '--format=*') {
            & $binary @args
            return
        }
    }
    # Put the command first if --color is in front of it.
    $at = if ($args[0] -eq '--color') { 2 } elseif ($args[0] -like '--color=*') { 1 } else { 0 }
    if ($at -and $args[$at] -in 'cd','wt','worktree','clone') {
        $args = @($args[$at]) + @($args[0..($at - 1)]) + @($args | Select-Object -Skip ($at + 1))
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
            $rest = @($args | Select-Object -Skip 1)
            if ("$($rest.Count):$($rest[0])" -match '^(0:|1:--color=|2:--color$)') {
                $target = & $binary pick --worktrees @rest
            } else {
                $target = & $binary path --cloned @rest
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
