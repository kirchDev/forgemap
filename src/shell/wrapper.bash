# forgemap shell integration — drop into your ~/.zshrc / ~/.bashrc:
#   eval "$(forgemap shell-init)"
#
# Changes directory here after cd, worktree selection, or a successful single-repository clone.

FORGEMAP_WRAPPER() {
  local option
  for option in "$@"; do
    case "$option" in
      --) break ;;
      --format|--format=*) command forgemap "$@"; return $? ;;
    esac
  done
  if [ "$1" = "cd" ]; then
    shift
    local target code=0
    if [ "$#" -eq 0 ]; then
      target=$(command forgemap pick --worktrees) || code=$?
    else
      target=$(command forgemap path --cloned "$1") || code=$?
    fi
    # A missing root makes the search exit 1, but the other roots can have a match.
    [ -z "$target" ] || builtin cd "$target" || return $?
    return "$code"
  fi
  if [ "$1" = "wt" ] || [ "$1" = "worktree" ]; then
    local arg target
    for arg in "$@"; do
      case "$arg" in -h|--help|add|remove) command forgemap "$@"; return $? ;; esac
    done
    target=$(command forgemap "$@") || return $?
    [ -n "$target" ] && builtin cd "$target"
    return
  fi
  if [ "$1" = "clone" ]; then
    local target code=0
    target=$(command forgemap "$@") || code=$?
    # Git Bash gets a Windows path.
    if [[ $code == 0 && ( $target == /* || $target == [A-Za-z]:* ) && -e "$target/.git" ]]; then
      builtin cd -- "$target"
      return
    fi
    [ -z "$target" ] || printf '%s\n' "$target"
    return "$code"
  fi
  command forgemap "$@"
}
