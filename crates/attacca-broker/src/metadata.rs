//! Album metadata editing (careful: this changes the user's library).
//!
//! `Library::Edit(LibraryEdit, cb)` with a by-value `LibraryEdit` whose
//! `Albums` is an `IList<AlbumEdit>` (LengthPrefixed). Each `AlbumEdit` field
//! is an `Edit*<T>` wrapper; Roon keeps user edits as a layer over the
//! metadata, and `ClearEdits = true` drops that layer again, so every edit
//! made here can be reverted exactly. Encoding as validated live by the
//! roon-api-reverse-engineering project.
//!
//! Only the album title is supported for now.

use crate::session::{Error, Session};
use crate::wire::Writer;

const API: &str = "Sooloos.Broker.Api";
const LENGTH_PREFIXED: i32 = 24;

fn edit_sig() -> String {
    format!("{API}.Library::Edit({API}.LibraryEdit, Base.ResultCallback)")
}

/// What to do with the album title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleEdit {
    /// Set a local title.
    Set(String),
    /// Drop the user's title edit (back to Roon's metadata).
    Clear,
}

/// Edit the title of the album with library id `album_id`.
pub async fn edit_album_title(session: &Session, album_id: i64, edit: &TitleEdit) -> Result<(), Error> {
    let lib = session
        .with_graph(|g| g.objects_of("Library").map(|l| l.oid).min())
        .ok_or_else(|| Error::Unsupported("no Library service".into()))?;

    // EditRequiredRef<string> { ClearEdits: bool (1), EditValue: string (2) }
    let wrap = format!("{API}.EditRequiredRef<string>");
    let wrap_members = [
        (format!("bool {wrap}::ClearEdits"), 2),
        (format!("string {wrap}::EditValue"), 20),
    ];
    let wrap_members: Vec<(&str, i32)> = wrap_members.iter().map(|(m, t)| (m.as_str(), *t)).collect();
    let title = match edit {
        TitleEdit::Set(t) => {
            let mut v = Writer::new();
            v.string(t);
            session.inline_struct(&wrap, &wrap_members, &[(2, v.into_bytes())])?
        }
        TitleEdit::Clear => session.inline_struct(&wrap, &wrap_members, &[(1, vec![1])])?,
    };

    // AlbumEdit { AlbumId: long (1), Title: Object (2) }
    let ae = format!("{API}.AlbumEdit");
    let ae_members = [
        (format!("long {ae}::AlbumId"), 1),
        (format!("{wrap} {ae}::Title"), 23),
    ];
    let ae_members: Vec<(&str, i32)> = ae_members.iter().map(|(m, t)| (m.as_str(), *t)).collect();
    let mut id = Writer::new();
    id.flex_long(album_id as u64);
    let album_edit = session.inline_struct(&ae, &ae_members, &[(1, id.into_bytes()), (2, title)])?;

    // LibraryEdit { Albums: IList<AlbumEdit> (1) }
    let le = format!("{API}.LibraryEdit");
    let le_members = [(format!("System.Collections.Generic.IList<{ae}> {le}::Albums"), LENGTH_PREFIXED)];
    let le_members: Vec<(&str, i32)> = le_members.iter().map(|(m, t)| (m.as_str(), *t)).collect();
    let mut albums = Writer::new();
    albums.collection(&[album_edit]);
    let edit = session.inline_struct(&le, &le_members, &[(1, albums.into_bytes())])?;

    session.call(lib, &edit_sig(), &edit).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature() {
        assert_eq!(
            edit_sig(),
            "Sooloos.Broker.Api.Library::Edit(Sooloos.Broker.Api.LibraryEdit, Base.ResultCallback)"
        );
    }
}
