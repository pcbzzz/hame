//! What rusqlite doesn't convert on its own: rows into domain types, and enums stored by
//! name.

use rusqlite::Row;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// A type read from one table's rows.
pub(crate) trait FromRow: Sized {
    const TABLE: &str;
    /// The columns [`FromRow::from_row`] reads.
    const COLUMNS: &str;

    /// Reads columns by name, so a query lacking one fails rather than misreading another.
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self>;
}

/// A field-less enum stored as its serde name (`waiting_for_approval`), the same name it
/// has on the wire.
pub(crate) struct Named<T>(pub T);

impl<T: Serialize> ToSql for Named<T> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        match serde_json::to_value(&self.0) {
            Ok(Value::String(name)) => Ok(ToSqlOutput::from(name)),
            Ok(other) => Err(rusqlite::Error::ToSqlConversionFailure(
                format!("{other} is not a name").into(),
            )),
            Err(e) => Err(rusqlite::Error::ToSqlConversionFailure(Box::new(e))),
        }
    }
}

impl<T: DeserializeOwned> FromSql for Named<T> {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let name = value.as_str()?;

        serde_json::from_value(Value::String(name.to_string()))
            .map(Named)
            .map_err(|e| FromSqlError::Other(Box::new(e)))
    }
}
