function fcd { FORGEMAP_WRAPPER cd @args }
Register-ArgumentCompleter -Native -CommandName 'fcd' -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)
    # Complete the line as if `forgemap cd` had been typed.
    $name = $commandAst.CommandElements[0].Extent
    $rest = $commandAst.Extent.Text.Substring($name.EndOffset - $commandAst.Extent.StartOffset)
    $line = 'FORGEMAP_WRAPPER cd' + $rest
    $cursor = 'FORGEMAP_WRAPPER cd'.Length + $cursorPosition - $name.EndOffset
    # The text of the command ends before a trailing space.
    (TabExpansion2 $line.PadRight($cursor) $cursor).CompletionMatches
}
