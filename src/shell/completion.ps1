Register-ArgumentCompleter -Native -CommandName 'FORGEMAP_WRAPPER' -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)
    # Pass literal argument tokens. Completion must never evaluate the command being edited.
    $words = @(foreach ($element in $commandAst.CommandElements) {
        if ($element.Extent.StartOffset -ge $cursorPosition) { break }
        if ($element.Extent.EndOffset -gt $cursorPosition) {
            $wordToComplete
        } elseif ($element -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
            $element.Value
        } else {
            $element.Extent.Text
        }
    })
    if ($wordToComplete -eq '') {
        if (!$PSNativeCommandArgumentPassing -or $PSNativeCommandArgumentPassing -eq 'Legacy') {
            $words += '""'
        } else {
            $words += ''
        }
    }
    $previous = $env:FORGEMAP_COMPLETE
    $encoding = $null
    try {
        # Windows would read the UTF-8 names in the code page of the console.
        if ([Environment]::OSVersion.Platform -eq 'Win32NT') {
            try {
                $console = [Console]::OutputEncoding
                [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
                $encoding = $console
            } catch { }
        }
        $env:FORGEMAP_COMPLETE = 'powershell'
        $binary = Get-Command forgemap -CommandType Application | Select-Object -First 1
        & $binary.Source '--' @words 2>$null | ForEach-Object {
            $value, $help = $_ -split "`t", 2
            if ($value) {
                if (!$help) { $help = $value }
                $insert = $value
                if ($value -match '[^\w./:\\=+-]') {
                    # PowerShell also reads these typographic quotes as single quotes.
                    $insert = "'" + ($value -replace "(['\u2018-\u201B])", '$1$1') + "'"
                }
                [System.Management.Automation.CompletionResult]::new($insert, $value, 'ParameterValue', $help)
            }
        }
    } finally {
        if ($encoding) { [Console]::OutputEncoding = $encoding }
        $env:FORGEMAP_COMPLETE = $previous
    }
}
