use cadre::{FlashPayload, prelude::*};
use garde::Validate;
use serde::Deserialize;
use topcoat::{
    router::{content::Json, error::SeeOther},
    view::{BoxView, ViewExt, view},
};

use crate::{AppRoutes, Note};

#[derive(Deserialize, Validate)]
pub struct CreateNoteForm {
    #[serde(default)]
    #[garde(length(min = 1, max = 120))]
    title: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 2000))]
    body: String,
}

flash_fields!(CreateNoteForm {
    title => TITLE,
    body => BODY,
});

pub fn home(cx: &Cx, routes: AppRoutes, mut db: Conn) -> BoxView<'_> {
    view! {
        let notes = Note::all().order_by(Note::fields().id().asc()).exec(&mut *db).await?;
        let flash = cx.flash();

        <html lang="en">
            <head><meta charset="utf-8"><title>"Starter notes"</title></head>
            <body>
                <h1>"Notes"</h1>
                if let Some(message) = flash.message() {
                    <p data-flash="message">(message)</p>
                }
                <ul>
                    for note in notes {
                        <li><strong>(note.title)</strong><p>(note.body)</p></li>
                    }
                </ul>
                <form (routes.create_note.url_static().form_attrs())>
                    <label>"Title" <input name=(CreateNoteForm::TITLE) value=(flash.old(CreateNoteForm::TITLE).unwrap_or_default()) required=(true) maxlength="120"></label>
                    for error in flash.errors(CreateNoteForm::TITLE) {
                        <p data-flash-error=(CreateNoteForm::TITLE)>(error)</p>
                    }
                    <label>"Body" <textarea name=(CreateNoteForm::BODY) required=(true) maxlength="2000">(flash.old(CreateNoteForm::BODY).unwrap_or_default())</textarea></label>
                    for error in flash.errors(CreateNoteForm::BODY) {
                        <p data-flash-error=(CreateNoteForm::BODY)>(error)</p>
                    }
                    <button type="submit">"Create note"</button>
                </form>
            </body>
        </html>
    }
    .boxed()
}

pub async fn create_note(
    cx: &Cx,
    routes: AppRoutes,
    mut db: Conn,
    form: ValidatedForm<CreateNoteForm>,
) -> Result<SeeOther> {
    let CreateNoteForm { title, body } = form.into_inner();
    let mut tx = db.begin().await?;
    Note::create()
        .title(title)
        .body(body)
        .created_at(tx.now_utc())
        .exec(&mut tx)
        .await?;
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.home.url_static(),
        FlashPayload::message("Note created."),
    )
    .await
}

pub async fn api_notes(_cx: &Cx, mut db: Conn) -> Result<Json<Vec<Note>>> {
    let notes = Note::all()
        .order_by(Note::fields().id().asc())
        .exec(&mut *db)
        .await?;
    Ok(Json(notes))
}
