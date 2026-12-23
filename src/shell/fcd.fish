function fcd --description "forgemap cd"
  FORGEMAP_WRAPPER cd $argv
end
complete --keep-order --exclusive --command fcd --arguments "(FORGEMAP_COMPLETE=fish forgemap -- forgemap cd (commandline --current-process --tokenize --cut-at-cursor)[2..] (commandline --current-token))"
