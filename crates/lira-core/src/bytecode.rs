//! Bytecode format definitions
//!
//! Defines the structure of .lic bytecode files.
//! See docs/lira/10-bytecode-format.md for the full specification.

use crate::{BYTECODE_MAGIC, BYTECODE_VERSION};
use alloc::string::String;
use alloc::vec::Vec;
#[cfg(not(feature = "std"))]
use hashbrown::HashMap;
// `hashbrown` backs `DebugInfo::get_local_names_at` when `feature = "std"` is disabled.
#[cfg(feature = "std")]
use hashbrown as _;
#[cfg(feature = "std")]
use std::collections::HashMap;

/// Bytecode file header
#[derive(Debug, Clone)]
pub struct BytecodeHeader {
    /// Magic number (BYTECODE_MAGIC)
    pub magic: u32,
    /// Format version
    pub version: u32,
    /// Flags (reserved)
    pub flags: u32,
    /// Entry point function index
    pub entry_point: u32,
    /// Number of constants in constant pool
    pub constant_count: u32,
    /// Number of functions
    pub function_count: u32,
}

impl BytecodeHeader {
    pub fn new(entry_point: u32, constant_count: u32, function_count: u32) -> Self {
        Self {
            magic: BYTECODE_MAGIC,
            version: BYTECODE_VERSION,
            flags: 0,
            entry_point,
            constant_count,
            function_count,
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.magic != BYTECODE_MAGIC {
            return Err("Invalid bytecode magic number");
        }
        if self.version != BYTECODE_VERSION {
            return Err("Unsupported bytecode version");
        }
        Ok(())
    }
}

/// Constant pool entry types
#[derive(Debug, Clone)]
pub enum Constant {
    /// Integer constant
    Int(i64),
    /// Floating point constant
    Float(f64),
    /// String constant
    String(String),
    /// Boolean constant
    Bool(bool),
    /// Null constant
    Null,
    /// Function reference (code offset)
    Function(usize),
}

/// Debug line information entry
/// Maps a range of bytecode offsets to a source line
#[derive(Debug, Clone)]
pub struct LineInfo {
    /// Start offset in bytecode
    pub start_offset: u32,
    /// End offset in bytecode (exclusive)
    pub end_offset: u32,
    /// Source line number (1-based)
    pub line: u32,
    /// Source column number (1-based)
    pub column: u32,
}

/// Local variable symbol information
/// Maps a local slot to its source name within a scope
#[derive(Debug, Clone)]
pub struct LocalSymbol {
    /// Local variable slot index
    pub slot: u16,
    /// Variable name in source code
    pub name: String,
    /// Scope depth (0 = function top-level)
    pub scope_depth: u16,
    /// Bytecode offset where this variable becomes valid
    pub start_offset: u32,
    /// Bytecode offset where this variable goes out of scope (0 = until function end)
    pub end_offset: u32,
}

/// Function symbol information
/// Maps a function's entry bytecode offset to its source name, so call frames
/// and stack traces can be labelled with the real function name.
#[derive(Debug, Clone)]
pub struct FunctionSymbol {
    /// Bytecode offset of the function's entry point
    pub code_offset: u32,
    /// Function name in source code
    pub name: String,
}

/// Debug information section
#[derive(Debug, Clone, Default)]
pub struct DebugInfo {
    /// Source file name
    pub source_file: Option<String>,
    /// Line number table
    pub line_table: Vec<LineInfo>,
    /// Local variable symbols
    pub local_symbols: Vec<LocalSymbol>,
    /// Function symbols (entry offset -> name)
    pub function_symbols: Vec<FunctionSymbol>,
}

impl DebugInfo {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a line info entry
    pub fn add_line(&mut self, start_offset: u32, end_offset: u32, line: u32, column: u32) {
        self.line_table.push(LineInfo {
            start_offset,
            end_offset,
            line,
            column,
        });
    }

    /// Look up the source location for a bytecode offset
    pub fn lookup(&self, offset: u32) -> Option<(u32, u32)> {
        for info in &self.line_table {
            if offset >= info.start_offset && offset < info.end_offset {
                return Some((info.line, info.column));
            }
        }
        None
    }

    /// Add a local symbol entry
    pub fn add_local_symbol(
        &mut self,
        slot: u16,
        name: String,
        scope_depth: u16,
        start_offset: u32,
    ) {
        self.local_symbols.push(LocalSymbol {
            slot,
            name,
            scope_depth,
            start_offset,
            end_offset: 0, // Will be patched when scope ends
        });
    }

    /// Look up the name for a local slot at a given bytecode offset
    pub fn lookup_local_name(&self, slot: u16, offset: u32) -> Option<&str> {
        // Find the most recent symbol for this slot that's valid at this offset
        self.local_symbols
            .iter()
            .rev()
            .find(|sym| {
                sym.slot == slot
                    && offset >= sym.start_offset
                    && (sym.end_offset == 0 || offset < sym.end_offset)
            })
            .map(|sym| sym.name.as_str())
    }

    /// Add a function symbol entry
    pub fn add_function_symbol(&mut self, code_offset: u32, name: String) {
        self.function_symbols
            .push(FunctionSymbol { code_offset, name });
    }

    /// Look up the name of the function whose entry point is `offset`
    pub fn function_name_at(&self, offset: u32) -> Option<&str> {
        self.function_symbols
            .iter()
            .find(|sym| sym.code_offset == offset)
            .map(|sym| sym.name.as_str())
    }

    /// Get all local names valid at a given offset, returning a map of slot -> name
    pub fn get_local_names_at(&self, offset: u32) -> HashMap<u16, &str> {
        let mut names = HashMap::new();
        for sym in &self.local_symbols {
            if offset >= sym.start_offset && (sym.end_offset == 0 || offset < sym.end_offset) {
                names.insert(sym.slot, sym.name.as_str());
            }
        }
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn header_validates_magic_and_version() {
        let header = BytecodeHeader::new(0, 2, 1);
        assert!(header.validate().is_ok());

        let mut bad_magic = header.clone();
        bad_magic.magic = 0;
        assert!(bad_magic.validate().is_err());

        let mut bad_version = header;
        bad_version.version = BYTECODE_VERSION + 1;
        assert!(bad_version.validate().is_err());
    }

    #[test]
    fn debug_info_tracks_lines_functions_and_scoped_locals() {
        let mut info = DebugInfo::new();
        info.add_line(0, 10, 1, 1);
        info.add_line(10, 20, 2, 5);
        info.add_function_symbol(0, "main".to_string());
        info.add_local_symbol(0, "outer".to_string(), 0, 0);
        info.add_local_symbol(1, "inner".to_string(), 1, 5);
        info.local_symbols[1].end_offset = 15;

        assert_eq!(info.lookup(4), Some((1, 1)));
        assert_eq!(info.lookup(12), Some((2, 5)));
        assert_eq!(info.lookup(20), None);
        assert_eq!(info.function_name_at(0), Some("main"));
        assert_eq!(info.function_name_at(4), None);

        assert_eq!(info.lookup_local_name(0, 2), Some("outer"));
        assert_eq!(info.lookup_local_name(1, 2), None);
        assert_eq!(info.lookup_local_name(1, 10), Some("inner"));
        assert_eq!(info.lookup_local_name(1, 15), None);

        let at_10 = info.get_local_names_at(10);
        assert_eq!(at_10.get(&0), Some(&"outer"));
        assert_eq!(at_10.get(&1), Some(&"inner"));

        let at_16 = info.get_local_names_at(16);
        assert_eq!(at_16.get(&0), Some(&"outer"));
        assert_eq!(at_16.get(&1), None);
    }
}
