# Terminal Assistance 셸 통합 (bash) — OSC 133: A 프롬프트 시작, B 프롬프트 끝, C 명령 실행 직전, D;종료코드
# 로그인 셸(-l)은 --init-file 을 무시한다. 그래서 앱이 -l 대신 --init-file 로 띄우고,
# 이 스크립트가 로그인 셸의 시작 파일 순서(/etc/profile → ~/.bash_profile | ~/.bash_login | ~/.profile)를 그대로 따른다.
if [ -r /etc/profile ]; then . /etc/profile; fi
if [ -r "$HOME/.bash_profile" ]; then . "$HOME/.bash_profile"
elif [ -r "$HOME/.bash_login" ]; then . "$HOME/.bash_login"
elif [ -r "$HOME/.profile" ]; then . "$HOME/.profile"
fi

# ── 훅 (macOS 기본 bash 3.2 에서도 동작하는 문법만 사용) ──
if [ -z "${__ta_integrated-}" ]; then
  __ta_integrated=1
  __ta_cmd_ran=
  __ta_in_prompt=
  __ta_prev_debug=

  # PROMPT_COMMAND 맨 앞 — 직전 명령의 종료 코드를 읽고, 사용자 항목이 $? 를 그대로 보도록 되돌려 준다
  __ta_prompt_begin() {
    local ret=$?
    __ta_in_prompt=1
    if [ -n "$__ta_cmd_ran" ]; then
      __ta_cmd_ran=
      printf '\033]133;D;%s\007' "$ret"
    fi
    return $ret
  }
  # PROMPT_COMMAND 맨 뒤 — 사용자 항목이 PS1 을 바꿔도 마지막에 표식을 붙인다
  __ta_prompt_end() {
    local ret=$?
    printf '\033]133;A\007'
    case $PS1 in
      *'133;B'*) ;;
      *) PS1="$PS1"'\[\033]133;B\007\]' ;;
    esac
    __ta_in_prompt=
    return $ret
  }
  __ta_status() { return "$1"; }
  # DEBUG trap: 프롬프트 처리 밖의 첫 명령 직전에 한 번만 C 를 낸다
  __ta_debug_trap() {
    local ret=$1
    if [ -z "$__ta_in_prompt" ] && [ -z "$__ta_cmd_ran" ] && [ -z "${COMP_LINE-}" ]; then
      case $BASH_COMMAND in
        __ta_*) ;;
        *) __ta_cmd_ran=1; printf '\033]133;C\007' ;;
      esac
    fi
    # 사용자가 이미 걸어 둔 DEBUG trap 을 그대로 이어서 실행 ($? 도 넘겨 준다)
    if [ -n "$__ta_prev_debug" ]; then
      __ta_status "$ret"
      eval "$__ta_prev_debug"
    fi
  }

  __ta_nl='
'
  # PROMPT_COMMAND 배열은 bash 5.1+ 에서만 전 원소를 실행한다 — 그 이전 버전은 문자열(첫 원소)로 취급
  if [ "${BASH_VERSINFO[0]}" -gt 5 ] || { [ "${BASH_VERSINFO[0]}" -eq 5 ] && [ "${BASH_VERSINFO[1]}" -ge 1 ]; }; then
    __ta_pc_array=1
  else
    __ta_pc_array=
  fi
  case "${__ta_pc_array}$(declare -p PROMPT_COMMAND 2>/dev/null)" in
    1"declare -a"*) PROMPT_COMMAND=(__ta_prompt_begin "${PROMPT_COMMAND[@]}" __ta_prompt_end) ;;
    *)
      if [ -n "${PROMPT_COMMAND-}" ]; then
        PROMPT_COMMAND="__ta_prompt_begin${__ta_nl}${PROMPT_COMMAND}${__ta_nl}__ta_prompt_end"
      else
        PROMPT_COMMAND="__ta_prompt_begin${__ta_nl}__ta_prompt_end"
      fi
      ;;
  esac
  unset __ta_nl __ta_pc_array

  __ta_t=$(trap -p DEBUG)
  if [ -n "$__ta_t" ]; then
    # trap -p 출력(trap -- '명령' DEBUG)을 셸 인용 규칙대로 풀어 명령 문자열만 꺼낸다
    __ta_capture() { __ta_prev_debug=$2; }
    eval "__ta_capture ${__ta_t#trap }"
    unset -f __ta_capture
  fi
  unset __ta_t
  trap '__ta_debug_trap "$?"' DEBUG
fi
