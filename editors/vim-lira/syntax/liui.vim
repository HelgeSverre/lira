" Vim syntax file for Lira UI (.liui)
" Language: Lira UI
" Maintainer: Lira contributors

if exists("b:current_syntax")
  finish
endif

" Embed Lira syntax for script { ... } blocks and ${ ... } reactive bindings
unlet! b:current_syntax
syn include @Lira syntax/lira.vim
unlet! b:current_syntax

" Comments
syn match liuiComment "//.*$" contains=liuiTodo
syn match liuiDocComment "///[^/].*$"
syn match liuiDocComment "///$"
syn region liuiBlockComment start="/\*" end="\*/" contains=liuiTodo,liuiBlockComment
syn keyword liuiTodo contained TODO FIXME XXX NOTE HACK BUG

" Top-level & component keywords
syn keyword liuiInclude import as export
syn keyword liuiKeyword component const fn
syn keyword liuiSection props state computed
syn keyword liuiLifecycle onMount onUpdate onUnmount
syn keyword liuiControl if in

" Directives (@if, @else, @for, @when, @slot, @fragment, @enter, @exit)
syn match liuiControlDirective "@\%(if\|else\|for\|when\)\>"
syn match liuiStructDirective "@\%(slot\|fragment\)\>"
syn match liuiAnimDirective "@\%(enter\|exit\)\>"
syn match liuiDirective "@[a-zA-Z_][a-zA-Z0-9_]*"

" Component name after `component`
syn match liuiComponentName "\<component\s\+\zs[A-Z][a-zA-Z0-9_]*"

" Method name after `fn`
syn match liuiFunction "\<fn\s\+\zs[a-zA-Z_][a-zA-Z0-9_]*"

" Widget / element names (PascalCase before `{`)
syn match liuiWidget "\<[A-Z][a-zA-Z0-9_]*\ze\s*{"

" Event properties and modifiers (onClick.stop.prevent:)
syn match liuiEventProp "\<on[A-Z][a-zA-Z0-9_]*\(\.[a-zA-Z_][a-zA-Z0-9_]*\)*\ze\s*:"

" Regular properties (identifier followed by `:`, not `::`)
syn match liuiProperty "\<[a-zA-Z_][a-zA-Z0-9_]*\ze\s*:[^:]"

" Embedded Lira script { ... } block (handles nested braces)
syn region liuiScriptBlock matchgroup=liuiSection start="\<script\s*{" end="}" contains=@Lira,liuiNestedLiraBrace
syn region liuiNestedLiraBrace contained matchgroup=liraBracket start="{" end="}" contains=@Lira,liuiNestedLiraBrace

" One-way reactive bindings ${ ... } (handles nested braces)
syn region liuiBinding matchgroup=liuiBindingDelim start="\${" end="}" contains=@Lira,liuiNestedLiraBrace

" Two-way binding operator and pipe lambdas
syn match liuiTwoWay "<=>"
syn match liuiSpread "\.\.\."
syn match liuiLambdaPipe "||"
syn match liuiLambdaPipe "|"
syn match liuiArrow "=>"
syn match liuiArrow "->"
syn match liuiOperator "[=?-]"

" Built-in types
syn keyword liuiType int int8 int16 int32 int64 uint uint8 uint16 uint32 uint64
syn keyword liuiType float float32 float64 bool string char void
syn keyword liuiType List Map Set Option Result Channel Element
syn match liuiTypeName "\<[A-Z][a-zA-Z0-9_]*\>"

" Literals
syn keyword liuiBoolean true false
syn keyword liuiConstant null
syn match liuiNumber "\<\d[0-9_]*\>"
syn match liuiNumber "\<0[xX][0-9a-fA-F][0-9a-fA-F_]*\>"
syn match liuiNumber "\<0[bB][01][01_]*\>"
syn match liuiNumber "\<0[oO][0-7][0-7_]*\>"
syn match liuiFloat "\<\d[0-9_]*\.\d[0-9_]*\([eE][+-]\?\d[0-9_]*\)\?\>"
syn match liuiFloat "\<\d[0-9_]*[eE][+-]\?\d[0-9_]*\>"

" Strings (single-line and multiline """...""")
syn region liuiString start=+"+ end=+"+ skip=+\\"+ contains=liuiEscape,liuiBinding
syn region liuiMultilineString start=+"""+ end=+"""+ contains=liuiEscape,liuiBinding
syn match liuiEscape contained "\\[nrt\\'\"\$0]"
syn match liuiEscape contained "\\u{[0-9a-fA-F]\{1,6}}"

" Delimiters
syn match liuiDelimiter "[,;:.]"
syn match liuiBracket "[(){}\[\]]"

" Highlighting links
hi def link liuiComment Comment
hi def link liuiBlockComment Comment
hi def link liuiDocComment SpecialComment
hi def link liuiTodo Todo

hi def link liuiInclude Include
hi def link liuiKeyword Keyword
hi def link liuiSection StorageClass
hi def link liuiLifecycle Function
hi def link liuiControl Conditional

hi def link liuiControlDirective Conditional
hi def link liuiStructDirective Keyword
hi def link liuiAnimDirective PreProc
hi def link liuiDirective PreProc

hi def link liuiComponentName Type
hi def link liuiWidget Structure
hi def link liuiFunction Function
hi def link liuiEventProp Special
hi def link liuiProperty Identifier

hi def link liuiBindingDelim Special
hi def link liuiTwoWay Operator
hi def link liuiSpread Operator
hi def link liuiLambdaPipe Operator
hi def link liuiArrow Operator
hi def link liuiOperator Operator

hi def link liuiType Type
hi def link liuiTypeName Type
hi def link liuiBoolean Boolean
hi def link liuiConstant Constant
hi def link liuiNumber Number
hi def link liuiFloat Float

hi def link liuiString String
hi def link liuiMultilineString String
hi def link liuiEscape SpecialChar

hi def link liuiDelimiter Delimiter
hi def link liuiBracket Delimiter

let b:current_syntax = "liui"
