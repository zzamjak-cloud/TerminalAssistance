# Terminal Assistance 셸 통합 — 사용자의 .zshrc 를 대신 읽고 OSC 133 훅을 건 뒤 ZDOTDIR 를 사용자 값으로 되돌린다.
__ta_dir=${${(%):-%x}:A:h}
# macOS /etc/zshrc 가 HISTFILE=${ZDOTDIR:-$HOME}/.zsh_history 로 잡아 두므로(ZDOTDIR 는 지금 이 폴더),
# 사용자 .zshrc 보다 먼저 원래 경로로 고쳐야 히스토리가 앱 데이터 폴더에 쌓이지 않는다.
if [[ ${HISTFILE-} == "$__ta_dir/.zsh_history" ]]; then HISTFILE=${TA_ORIG_ZDOTDIR:-$HOME}/.zsh_history; fi
# 이 시점부터 ZDOTDIR 는 사용자 값 — 이후 .zlogin·.zlogout 은 zsh 가 사용자 파일을 직접 읽는다
if [[ -n ${TA_ORIG_ZDOTDIR-} ]]; then ZDOTDIR=$TA_ORIG_ZDOTDIR; else unset ZDOTDIR; fi
if [[ -r ${ZDOTDIR:-$HOME}/.zshrc ]]; then builtin source "${ZDOTDIR:-$HOME}/.zshrc"; fi
if [[ -r $__ta_dir/ta-integration.zsh ]]; then builtin source "$__ta_dir/ta-integration.zsh"; fi
unset TA_ORIG_ZDOTDIR __ta_dir
