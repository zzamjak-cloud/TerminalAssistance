# Terminal Assistance 셸 통합 — 사용자의 .zprofile 을 대신 읽는다 (.zshenv 설명 참고).
__ta_dir=${${(%):-%x}:A:h}
if [[ -n ${TA_ORIG_ZDOTDIR-} ]]; then ZDOTDIR=$TA_ORIG_ZDOTDIR; else unset ZDOTDIR; fi
if [[ -r ${ZDOTDIR:-$HOME}/.zprofile ]]; then builtin source "${ZDOTDIR:-$HOME}/.zprofile"; fi
TA_ORIG_ZDOTDIR=${ZDOTDIR-}
ZDOTDIR=$__ta_dir
unset __ta_dir
