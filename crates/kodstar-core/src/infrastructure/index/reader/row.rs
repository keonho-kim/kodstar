// Purpose: 심볼 열 순서와 원본 경로·복수 정의·패키지 정보의 복원을 한곳에서 관리한다.
// Pattern: Row Mapper.
// Usage: 객체 선택과 배치 조회가 같은 SELECT 열과 디코더를 사용한다.
// Related: crates/kodstar-core/src/infrastructure/index/reader.rs, crates/kodstar-core/src/application/query/selection.rs.

use super::{definitions, lisp_metadata};
use crate::domain::{diagnostics::Result, source::SourceSpan, symbols::Symbol};
use crate::infrastructure::cache::paths::{encoding, path_from_bytes};
use rusqlite::{Connection, Row};

pub(crate) const SYMBOL_COLUMNS: &str = "
    COALESCE((SELECT canonical_id FROM symbol_aliases WHERE symbol_id=s.id),s.id),
    s.logical_key,s.name,s.qualified_name,s.kind,s.language,f.display_path,
    s.start_byte,s.end_byte,s.line,s.column_byte,s.end_line,s.end_column_byte,
    s.signature,s.condition,
    COALESCE((SELECT canonical_id FROM symbol_aliases WHERE symbol_id=s.owner_id),s.owner_id),
    f.path,f.module,f.package,s.scope_id,
    (1+(SELECT COUNT(*) FROM symbol_aliases WHERE canonical_id=
        COALESCE((SELECT canonical_id FROM symbol_aliases WHERE symbol_id=s.id),s.id)))";

pub(crate) fn decode(connection: &Connection, row: &Row<'_>) -> Result<Symbol> {
    let raw: Vec<u8> = row.get(16)?;
    let path = path_from_bytes(&raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(16, rusqlite::types::Type::Blob, Box::new(error))
    })?;
    let mut symbol = Symbol {
        id: row.get(0)?,
        logical_key: row.get(1)?,
        name: row.get(2)?,
        qualified_name: row.get(3)?,
        kind: row.get(4)?,
        language: row.get(5)?,
        file: row.get(6)?,
        file_encoding: encoding(&path),
        definition: SourceSpan {
            start_byte: row.get(7)?,
            end_byte: row.get(8)?,
            line: row.get(9)?,
            column: row.get(10)?,
            end_line: row.get(11)?,
            end_column: row.get(12)?,
        },
        definitions: Vec::new(),
        signature: row.get(13)?,
        condition: row.get(14)?,
        owner: row.get(15)?,
        module: row.get(17)?,
        package: row.get(18)?,
        scope: row.get(19)?,
    };
    definitions::attach(connection, &mut symbol, row.get(20)?)?;
    lisp_metadata::attach(connection, &mut symbol)?;
    Ok(symbol)
}
