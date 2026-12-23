function fcd {
  \FORGEMAP_WRAPPER cd "$@"
}
if (( $+functions[compdef] )); then
  # Complete the line as if `forgemap cd` had been typed.
  _forgemap_complete_cd() {
    words=(forgemap cd "${(@)words[2,-1]}")
    (( CURRENT++ ))
    _clap_dynamic_completer_forgemap
  }
  compdef _forgemap_complete_cd fcd
fi
