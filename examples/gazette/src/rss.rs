//! Standards-compliant RSS 2.0 XML feed generator projecting strictly live published revisions.

use jiff::{Timestamp, tz::TimeZone};

use crate::editorial::PublishedStory;

/// Escapes all five XML predefined entities so untrusted text can never break XML structure
/// or inject elements.
#[must_use]
pub fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Formats a UTC `Timestamp` as RFC 2822 for RSS `<pubDate>` / `<lastBuildDate>`.
#[must_use]
pub fn format_rfc2822(ts: Timestamp) -> String {
    ts.to_zoned(TimeZone::UTC)
        .strftime("%a, %d %b %Y %H:%M:%S +0000")
        .to_string()
}

/// Renders an RSS 2.0 feed for the given live published stories.
#[must_use]
pub fn render_rss_feed(
    public_origin: &str,
    feed_path: &str,
    stories: &[PublishedStory],
    now: Timestamp,
) -> String {
    let origin = public_origin.trim_end_matches('/');
    let feed_url = format!("{origin}{feed_path}");
    let home_url = format!("{origin}/");
    let build_date = stories.first().map_or(now, |s| s.published_at);

    let mut xml = String::with_capacity(2048);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<rss version=\"2.0\" xmlns:atom=\"http://www.w3.org/2005/Atom\">\n");
    xml.push_str("  <channel>\n");
    xml.push_str("    <title>The Gazette</title>\n");
    xml.push_str(&format!("    <link>{}</link>\n", escape_xml(&home_url)));
    xml.push_str(
        "    <description>An independent magazine of reporting, essays, and public works.</description>\n",
    );
    xml.push_str("    <language>en-us</language>\n");
    xml.push_str(&format!(
        "    <lastBuildDate>{}</lastBuildDate>\n",
        format_rfc2822(build_date)
    ));
    xml.push_str(&format!(
        "    <atom:link href=\"{}\" rel=\"self\" type=\"application/rss+xml\" />\n",
        escape_xml(&feed_url)
    ));

    for item in stories {
        let story_url = format!("{origin}/stories/{}", item.story.slug);
        xml.push_str("    <item>\n");
        xml.push_str(&format!(
            "      <title>{}</title>\n",
            escape_xml(&item.revision.title)
        ));
        xml.push_str(&format!("      <link>{}</link>\n", escape_xml(&story_url)));
        xml.push_str(&format!(
            "      <guid isPermaLink=\"true\">{}</guid>\n",
            escape_xml(&story_url)
        ));
        xml.push_str(&format!(
            "      <pubDate>{}</pubDate>\n",
            format_rfc2822(item.published_at)
        ));
        xml.push_str(&format!(
            "      <author>{}</author>\n",
            escape_xml(&item.author.name)
        ));
        xml.push_str(&format!(
            "      <description>{}</description>\n",
            escape_xml(&item.revision.summary)
        ));
        for topic in &item.topics {
            xml.push_str(&format!(
                "      <category>{}</category>\n",
                escape_xml(&topic.name)
            ));
        }
        xml.push_str("    </item>\n");
    }

    xml.push_str("  </channel>\n");
    xml.push_str("</rss>\n");
    xml
}
