; Lira outline queries for Zed

(function_declaration
  name: (identifier) @name) @item

(extern_function_declaration
  name: (identifier) @name) @item

(method_declaration
  name: (identifier) @name) @item

(struct_declaration
  name: (type_identifier) @name) @item

(class_declaration
  name: (type_identifier) @name) @item

(enum_declaration
  name: (type_identifier) @name) @item

(trait_declaration
  name: (type_identifier) @name) @item

(impl_block
  type: (type_identifier) @name) @item
