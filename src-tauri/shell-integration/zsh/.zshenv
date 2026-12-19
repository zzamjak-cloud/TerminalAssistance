# Terminal Assistance 셸 통합 — 사용자의 .zshenv 를 대신 읽는다.
# 앱이 ZDOTDIR 를 이 폴더로 지정해 띄웠다. 사용자 파일을 읽는 동안에는 ZDOTDIR 를 사용자 값으로 되돌려
# $ZDOTDIR 를 참조하는 사용자 설정이 깨지지 않게 한다.
if [[ -n ${TA_ORIG_ZDOTDIR-} ]]; then ZDOTDIR=$TA_ORIG_ZDOTDIR; else unset ZDOTDIR; fi
if [[ -r ${ZDOTDIR:-$HOME}/.zshenv ]]; then builtin source "${ZDOTDIR:-$HOME}/.zshenv"; fi
# 사용자 .zshenv 가 ZDOTDIR 를 지정했다면 그 값이 사용자 값이다
TA_ORIG_ZDOTDIR=${ZDOTDIR-}
if [[ -o interactive ]]; then
  ZDOTDIR=${${(%):-%x}:A:h}
else
  # 비대화형 셸은 .zshenv 만 읽는다 — 통합 흔적을 남기지 않는다
  unset TA_ORIG_ZDOTDIR
fi
