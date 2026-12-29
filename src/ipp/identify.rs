use crate::backend::Backend;
use crate::printer::Printer;

use super::wire::{Attribute, KEYWORD, TEXT};
use super::{
    ATTRIBUTES_UNSUPPORTED, BAD_REQUEST, OK, OPERATION_UNSUPPORTED, OperationResponse, attribute,
    unsupported,
};

pub(super) const OPERATION: u16 = 0x003c;

pub(super) fn actions(printer: &Printer, backend: &dyn Backend) -> &'static [&'static str] {
    if backend.name() == printer.backend {
        backend.identify_actions(printer)
    } else {
        &[]
    }
}

pub(super) async fn respond(
    operation: &[Attribute],
    printer: &Printer,
    backend: &dyn Backend,
) -> Result<OperationResponse, u16> {
    let supported = actions(printer, backend);
    let default = supported.first().ok_or(OPERATION_UNSUPPORTED)?;
    let requested = if let Some(attr) = attribute(operation, "identify-actions") {
        let values = attr
            .values
            .iter()
            .map(|value| value.as_str(KEYWORD).ok_or(BAD_REQUEST))
            .collect::<Result<Vec<_>, _>>()?;
        if values.iter().any(|action| !supported.contains(action)) {
            return Ok(unsupported(ATTRIBUTES_UNSUPPORTED, [attr.clone()]));
        }
        values
    } else {
        vec![*default]
    };
    let message = attribute(operation, "message")
        .map(|attr| {
            attr.single()
                .and_then(|value| value.as_str(TEXT))
                .filter(|value| value.len() <= 127 && !value.contains('\0'))
                .ok_or(BAD_REQUEST)
        })
        .transpose()?;
    backend
        .identify(printer, &requested, message)
        .await
        .map_err(|error| {
            tracing::warn!(%error, printer_id = %printer.id, "Unable to identify printer");
            0x0500_u16
        })?;
    Ok((OK, Vec::new()))
}
