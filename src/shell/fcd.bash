function fcd {
  \FORGEMAP_WRAPPER cd "$@"
}
_forgemap_complete_cd() {
    # Complete the line as if `forgemap cd` had been typed.
    local command=${COMP_WORDS[0]}
    local -a rest=("${COMP_WORDS[@]:1}")
    local COMP_LINE="forgemap cd${COMP_LINE#*"$command"}"
    local COMP_POINT=$((COMP_POINT + 11 - ${#command})) COMP_CWORD=$((COMP_CWORD + 1))
    local -a COMP_WORDS=(forgemap cd "${rest[@]}")
    _forgemap_complete "$@"
}
complete -o bashdefault -o fullquote -F _forgemap_complete_cd fcd 2>/dev/null ||
    complete -o bashdefault -o filenames -F _forgemap_complete_cd fcd
