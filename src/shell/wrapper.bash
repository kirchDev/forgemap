# forgemap shell integration — drop into your ~/.zshrc / ~/.bashrc:
#   eval "$(forgemap shell-init)"
#
# Changes directory here after cd, worktree selection, or a successful single-repository clone.

FORGEMAP_WRAPPER() {
  local option color="" name="${1-}"
  case "${1-}" in
    --color) color="--color=${2-}" name="${3-}" ;;
    --color=*) color="${1-}" name="${2-}" ;;
  esac
  if [[ ( $name == cd || $name == path ) && ${OSTYPE-} == msys* && ${MSYS2_ARG_CONV_EXCL-} != '*' ]]; then
    local previous=""
    for option in "$@"; do
      # Git Bash rebases slash-prefixed slugs onto its installation directory.
      if [[ $option == /* && $option != *';'* && $previous != --config && ! -e "$option" && ! -L "$option" ]]; then
        local -x MSYS2_ARG_CONV_EXCL="${MSYS2_ARG_CONV_EXCL:+$MSYS2_ARG_CONV_EXCL;}$option"
      fi
      previous=$option
    done
  fi
  for option in "$@"; do
    case "$option" in
      --) break ;;
      --format|--format=*) command forgemap "$@"; return $? ;;
    esac
  done
  # Put the command first if --color is in front of it.
  case "$color:$name" in
    --color=*:cd|--color=*:wt|--color=*:worktree|--color=*:clone)
      [ "${1-}" != "--color" ] || shift
      shift 2
      set -- "$name" "$color" "$@"
      ;;
  esac
  if [ "${1-}" = "cd" ]; then
    shift
    local target code=0
    case "$#:${1-}" in
      0:*|1:--color=*|2:--color) target=$(command forgemap pick --worktrees "$@") || code=$? ;;
      *) target=$(command forgemap path --cloned "$@") || code=$? ;;
    esac
    # A missing root makes the search exit 1, but the other roots can have a match.
    [ -z "$target" ] || builtin cd "$target" || return $?
    return "$code"
  fi
  if [ "${1-}" = "wt" ] || [ "${1-}" = "worktree" ]; then
    local arg target
    for arg in "$@"; do
      case "$arg" in -h|--help|add|remove) command forgemap "$@"; return $? ;; esac
    done
    target=$(command forgemap "$@") || return $?
    [ -n "$target" ] && builtin cd "$target"
    return
  fi
  if [ "${1-}" = "clone" ]; then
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
