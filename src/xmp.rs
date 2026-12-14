use crate::vault::{MediaRecord, Vault};
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Return the sidecar path `<photo>.<ext>.xmp` next to an image file.
pub fn sidecar_path_for(media_path: &Path) -> PathBuf {
    let mut name = media_path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(".xmp");
    media_path.with_file_name(name)
}

fn escape_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Build an XMP sidecar XML payload containing rating, description, and tags.
pub fn render_xmp(rec: &MediaRecord) -> String {
    let description_block = if rec.comment.trim().is_empty() {
        String::new()
    } else {
        format!(
            "      <dc:description>\n        <rdf:Alt>\n          <rdf:li xml:lang=\"x-default\">{}</rdf:li>\n        </rdf:Alt>\n      </dc:description>\n",
            escape_xml(&rec.comment)
        )
    };

    let subject_block = if rec.tags.is_empty() {
        String::new()
    } else {
        let items = rec
            .tags
            .iter()
            .map(|t| format!("          <rdf:li>{}</rdf:li>", escape_xml(t)))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "      <dc:subject>\n        <rdf:Bag>\n{items}\n        </rdf:Bag>\n      </dc:subject>\n"
        )
    };

    format!(
        "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"ESPER\">\n\
  <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
    <rdf:Description rdf:about=\"\"\n\
        xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\n\
        xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n\
        xmp:Rating=\"{}\">\n\
{description_block}{subject_block}    </rdf:Description>\n\
  </rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>\n",
        rec.rating.clamp(0, 5)
    )
}

/// Export XMP sidecars on demand for the specified media records.
pub fn export_sidecars(vault: &Vault, records: &[MediaRecord]) -> Result<usize> {
    let mut written = 0usize;
    for rec in records {
        if rec.is_missing {
            continue;
        }
        let abs = vault.abs_path_for(&rec.rel_path);
        if !abs.exists() {
            continue;
        }
        let sidecar = sidecar_path_for(&abs);
        let xml = render_xmp(rec);
        fs::write(&sidecar, xml)
            .with_context(|| format!("failed to write XMP sidecar {}", sidecar.display()))?;
        written += 1;
    }
    Ok(written)
}
