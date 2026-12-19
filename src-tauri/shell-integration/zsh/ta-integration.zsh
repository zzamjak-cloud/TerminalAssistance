# Terminal Assistance 셸 통합 (zsh) — OSC 133: A 프롬프트 시작, B 프롬프트 끝, C 명령 실행 직전, D;종료코드
[[ -o interactive ]] || return 0
(( ${+__ta_integrated} )) && return 0
typeset -g __ta_integrated=1 __ta_cmd_ran=0

# 사용자 precmd 보다 먼저 돌려 명령의 종료 코드($?)를 읽는다
__ta_precmd_first() {
  local __ta_ret=$?
  if (( __ta_cmd_ran )); then
    __ta_cmd_ran=0
    builtin print -rn -- $'\e]133;D;'$__ta_ret$'\a'
  fi
  return $__ta_ret
}
__ta_preexec() {
  __ta_cmd_ran=1
  builtin print -rn -- $'\e]133;C\a'
}
# 마지막에 돌아 프롬프트 시작(A)을 알리고 PS1 끝에 프롬프트 끝(B) 표식을 덧붙인다 —
# 프롬프트 프레임워크가 PS1 을 매번 다시 만들어도 이 훅이 뒤에서 다시 붙인다
__ta_precmd_last() {
  local __ta_ret=$?
  builtin print -rn -- $'\e]133;A\a'
  [[ $PS1 == *'133;B'* ]] || PS1+=$'%{\e]133;B\a%}'
  return $__ta_ret
}
autoload -Uz add-zsh-hook
add-zsh-hook preexec __ta_preexec
add-zsh-hook precmd __ta_precmd_last
precmd_functions=(__ta_precmd_first ${precmd_functions:#__ta_precmd_first})
