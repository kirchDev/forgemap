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
  local -a invoke=(command forgemap)
  local exclusions="${MSYS2_ARG_CONV_EXCL-}"
  # Recent MSYS Bash reports cygwin and still sets MSYSTEM through the launcher.
  if [[ ( $name == cd || $name == path ) && $exclusions != '*' &&
        ( ${OSTYPE-} == msys* || ( ${OSTYPE-} == cygwin* && -n ${MSYSTEM-} ) ) ]]; then
    local previous=""
    for option in "$@"; do
      if [[ $option == /* && $option != *';'* && $previous != --config && ! -e "$option" && ! -L "$option" ]]; then
        exclusions="${exclusions:+$exclusions;}$option"
      fi
      previous=$option
    done
    if [[ $exclusions != "${MSYS2_ARG_CONV_EXCL-}" ]]; then
      # MSYS reads exclusions from the process that launches the native executable.
      invoke=(command /usr/bin/env "MSYS2_ARG_CONV_EXCL=$exclusions" forgemap)
    fi
  fi
  for option in "$@"; do
    case "$option" in
      --) break ;;
      --json|--format|--format=*) "${invoke[@]}" "$@"; return $? ;;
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
      *) target=$("${invoke[@]}" path --cloned "$@") || code=$? ;;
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
  "${invoke[@]}" "$@"
}
