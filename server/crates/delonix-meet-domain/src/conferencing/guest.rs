//! Quem entra numa sala sem conta.

use super::room::Room;
use delonix_meet_core::DomainError;

/// Comprimento máximo do nome, em caracteres (não bytes: «João» são 4).
pub const DISPLAY_NAME_MAX_CHARS: usize = 60;

/// Valida e normaliza o nome que o convidado escreveu.
///
/// Recusa (não limpa em silêncio) o que é controlo ou formatação invisível:
/// um `U+202E` inverte a leitura do nome no ecrã do anfitrião e deixa alguém
/// apresentar-se como «oirártsinimdA», e um `\n` parte a linha da auditoria.
/// Espaços repetidos colapsam-se — não enganam ninguém, só estragam o layout.
pub fn validate_display_name(raw: &str) -> Result<String, DomainError> {
    if raw.chars().any(is_forbidden_char) {
        return Err(DomainError::invalid(
            "invalid_argument",
            "display_name não pode ter caracteres de controlo ou invisíveis",
        ));
    }
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let len = name.chars().count();
    if len == 0 || len > DISPLAY_NAME_MAX_CHARS {
        return Err(DomainError::invalid(
            "invalid_argument",
            format!("display_name tem de ter 1–{DISPLAY_NAME_MAX_CHARS} caracteres"),
        ));
    }
    Ok(name)
}

/// Controlo (C0/C1, que inclui `\n` e `\t`) e formatação invisível: marcas e
/// sobreposições de direcção, larguras zero, separadores de linha/parágrafo e
/// o BOM.
fn is_forbidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{061C}'
        )
}

/// A sala aceita convidados sem conta?
pub fn ensure_accepts_guests(room: &Room) -> Result<(), DomainError> {
    match room.allow_guests {
        true => Ok(()),
        false => Err(DomainError::forbidden("permission_denied").with_message("forbidden")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use delonix_meet_core::ErrorKind;
    use uuid::Uuid;

    // ---- nome ----

    #[test]
    fn nome_valido_e_normalizado() {
        assert_eq!(
            validate_display_name("  Ana   Maria ").unwrap(),
            "Ana Maria"
        );
        assert_eq!(validate_display_name("João").unwrap(), "João");
        // 60 caracteres (não bytes) passam: «ã» são dois bytes.
        let sessenta = "ã".repeat(60);
        assert_eq!(validate_display_name(&sessenta).unwrap(), sessenta);
    }

    #[test]
    fn nome_vazio_ou_longo_e_recusado() {
        for n in ["", "   ", &"a".repeat(61)] {
            assert!(
                matches!(
                    validate_display_name(n),
                    Err(DomainError {
                        kind: ErrorKind::InvalidArgument,
                        ..
                    })
                ),
                "{n:?} devia ser recusado"
            );
        }
    }

    #[test]
    fn nome_com_controlo_ou_invisiveis_e_recusado() {
        // `\n` partia a linha da auditoria; U+202E invertia o nome no ecrã do
        // anfitrião; U+200B faz dois nomes iguais parecerem diferentes.
        for n in [
            "Ana\nAdmin",
            "Ana\tB",
            "\u{202E}nimdA",
            "An\u{200B}a",
            "\u{FEFF}Ana",
            "A\u{0007}",
            "A\u{2066}B",
        ] {
            assert!(
                matches!(
                    validate_display_name(n),
                    Err(DomainError {
                        kind: ErrorKind::InvalidArgument,
                        ..
                    })
                ),
                "{n:?} devia ser recusado"
            );
        }
    }

    #[test]
    fn sala_sem_convidados_da_403() {
        let room = |allow_guests| Room {
            id: Uuid::from_u128(1),
            code: "abc-defg-hij".into(),
            name: "Reunião".into(),
            owner_id: Uuid::from_u128(2),
            topology: "sfu".into(),
            waiting_room: false,
            e2ee: false,
            format: "normal".into(),
            allow_guests,
            created_at: chrono::DateTime::UNIX_EPOCH,
        };
        assert!(ensure_accepts_guests(&room(true)).is_ok());
        let refused = ensure_accepts_guests(&room(false)).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::PermissionDenied);
    }
}
