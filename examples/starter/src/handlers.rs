use cadre::{
    Cx, CxExt, Flash, FlashPayload, Result, ValidatedForm, begin_write,
    forms::{FlashOldInput, Flashable},
};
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

impl Flashable for CreateNoteForm {
    const ALLOWED_RAW_FIELDS: &'static [&'static str] = &["title", "body"];

    fn write_flash_old_input(&self, out: &mut FlashOldInput) {
        let Self { title, body } = self;
        out.insert("title", title);
        out.insert("body", body);
    }
}

pub fn home(cx: &Cx, routes: AppRoutes) -> BoxView<'_> {
    view! {
        let notes = Note::all().order_by(Note::fields().id().asc()).exec(&mut cx.db()?).await?;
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
                    <label>"Title" <input name="title" value=(flash.old("title").unwrap_or_default()) required=(true) maxlength="120"></label>
                    for error in flash.errors("title") {
                        <p data-flash-error="title">(error)</p>
                    }
                    <label>"Body" <textarea name="body" required=(true) maxlength="2000">(flash.old("body").unwrap_or_default())</textarea></label>
                    for error in flash.errors("body") {
                        <p data-flash-error="body">(error)</p>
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
    form: ValidatedForm<CreateNoteForm>,
) -> Result<SeeOther> {
    let CreateNoteForm { title, body } = form.into_inner();
    let mut db = cx.db()?;
    let mut tx = begin_write(cx, &mut db).await?;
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

pub async fn api_notes(cx: &Cx) -> Result<Json<Vec<Note>>> {
    let notes = Note::all()
        .order_by(Note::fields().id().asc())
        .exec(&mut cx.db()?)
        .await?;
    Ok(Json(notes))
}
