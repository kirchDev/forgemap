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
    local target
    if [ "$#" -eq 0 ]; then
      target=$(command forgemap pick --worktrees) || return $?
    else
      target=$(command forgemap path --cloned "$1") || return $?
    fi
    [ -n "$target" ] && builtin cd "$target"
    return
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
    if [[ $code == 0 && $target == /* && -e "$target/.git" ]]; then
      builtin cd -- "$target"
      return
    fi
    [ -z "$target" ] || printf '%s\n' "$target"
    return "$code"
  fi
  command forgemap "$@"
}
