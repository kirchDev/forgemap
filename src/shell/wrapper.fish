# forgemap shell integration — drop into your ~/.config/fish/config.fish:
#   forgemap shell-init fish | source

function FORGEMAP_WRAPPER --description "forgemap with checkout navigation"
  for option in $argv
    switch "$option"
      case --
        break
      case --format '--format=*'
        command forgemap $argv
        return $status
    end
  end
  if test (count $argv) -ge 1 -a "$argv[1]" = "cd"
    set --erase argv[1]
    set -l target
    set -l code 0
    if test (count $argv) -eq 0
      set target (command forgemap pick --worktrees); or set code $status
    else
      set target (command forgemap path --cloned $argv[1]); or set code $status
    end
    # A missing root makes the search exit 1, but the other roots can have a match.
    if test -n "$target"
      builtin cd $target; or return $status
    end
    return $code
  end
  if contains -- "$argv[1]" wt worktree
    for arg in $argv
      if contains -- "$arg" -h --help add remove
        command forgemap $argv
        return $status
      end
    end
    set -l target (command forgemap $argv); or return $status
    test -n "$target"; and builtin cd $target
    return
  end
  if test "$argv[1]" = clone
    set -l target (command forgemap $argv | string collect)
    set -l code $pipestatus[1]
    if test $code -eq 0; and string match -q '/*' -- "$target"; and test -e "$target/.git"
      builtin cd -- "$target"
      return
    end
    if test (count $target) -gt 0
      printf '%s\n' $target
    end
    return $code
  end
  command forgemap $argv
end
