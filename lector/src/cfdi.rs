//! Factura electrónica mexicana (CFDI 3.3 y 4.0), escrita como la leería una persona.

use std::fmt::Write;

use roxmltree::{Document, Node};

const ESPACIOS: [&str; 2] = ["http://www.sat.gob.mx/cfd/4", "http://www.sat.gob.mx/cfd/3"];

/// `None` si no es una factura.
pub fn leer(xml: &str) -> Option<String> {
    let documento = Document::parse(xml).ok()?;
    let factura = documento.root_element();
    let espacio = factura.tag_name().namespace()?;
    if factura.tag_name().name() != "Comprobante" || !ESPACIOS.contains(&espacio) {
        return None;
    }
    let dato = |nodo: Node, nombre: &str| nodo.attribute(nombre).unwrap_or_default().to_owned();
    let hijo = |nodo: Node<'_, '_>, nombre: &str| {
        nodo.children()
            .find(|n| n.has_tag_name((espacio, nombre)))
            .map(|n| n.id())
    };
    let moneda = dato(factura, "Moneda");
    let clase = match factura.attribute("TipoDeComprobante") {
        Some("E") => "Nota de crédito",
        Some("P") => "Comprobante de pago",
        Some("N") => "Recibo de nómina",
        Some("T") => "Traslado",
        _ => "Factura",
    };
    let fecha = dato(factura, "Fecha");
    let titulo = [clase, &dato(factura, "Serie"), &dato(factura, "Folio")].join(" ");
    let mut texto = titulo.split_whitespace().collect::<Vec<_>>().join(" ");
    let _ = write!(
        texto,
        " del {}",
        fecha.split('T').next().unwrap_or_default()
    );

    for papel in ["Emisor", "Receptor"] {
        if let Some(quien) = hijo(factura, papel).and_then(|id| documento.get_node(id)) {
            let _ = write!(
                texto,
                "\n{papel}: {} (RFC {})",
                dato(quien, "Nombre"),
                dato(quien, "Rfc")
            );
        }
    }
    for (nombre, clave) in [
        ("Subtotal", "SubTotal"),
        ("Descuento", "Descuento"),
        ("Total", "Total"),
    ] {
        if let Some(importe) = factura.attribute(clave) {
            let _ = write!(texto, "\n{nombre}: {importe} {moneda}");
        }
    }
    let folio_fiscal = documento
        .descendants()
        .find(|n| n.tag_name().name() == "TimbreFiscalDigital")
        .and_then(|timbre| timbre.attribute("UUID"));
    if let Some(folio) = folio_fiscal {
        let _ = write!(texto, "\nFolio fiscal: {folio}");
    }
    let conceptos = hijo(factura, "Conceptos").and_then(|id| documento.get_node(id));
    texto.push_str("\nConceptos:");
    for concepto in conceptos
        .iter()
        .flat_map(Node::children)
        .filter(Node::is_element)
    {
        let _ = write!(
            texto,
            "\n{} × {}, a {}: {}",
            dato(concepto, "Cantidad"),
            dato(concepto, "Descripcion"),
            dato(concepto, "ValorUnitario"),
            dato(concepto, "Importe"),
        );
    }
    Some(texto)
}
