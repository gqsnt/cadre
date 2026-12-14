use jiff::Timestamp;
use serde::{Serialize, Serializer};
use toasty::Model;

cadre::id_types!(NoteId);

#[derive(Model, Serialize)]
#[table = "notes"]
pub struct Note {
    #[key]
    #[auto]
    pub id: NoteId,
    pub title: String,
    pub body: String,
    #[serde(serialize_with = "serialize_timestamp")]
    pub created_at: Timestamp,
}

fn serialize_timestamp<S: Serializer>(
    timestamp: &Timestamp,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(timestamp)
}
