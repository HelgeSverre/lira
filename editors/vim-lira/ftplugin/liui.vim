" Vim filetype plugin for Lira UI (.liui)
" Language: Lira UI
" Maintainer: Lira contributors

if exists("b:did_ftplugin")
  finish
endif
let b:did_ftplugin = 1

setlocal commentstring=//\ %s
setlocal tabstop=4
setlocal shiftwidth=4
setlocal softtabstop=4
setlocal expandtab
setlocal autoindent
setlocal smartindent

let b:undo_ftplugin = "setl com< cms< ts< sw< sts< et< ai< si<"
