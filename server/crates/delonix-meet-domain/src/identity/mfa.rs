//! MFA por TOTP (RFC 6238) e códigos de recuperação.
//!
//! Implementado aqui em vez de por dependência nova: o HMAC-SHA-1, o base64 e o
//! argon2 já são dependências, e o algoritmo são trinta linhas com **vectores de
//! teste oficiais** no RFC — o que dá uma verificação independente muito melhor
//! do que confiar numa crate. Os vectores do RFC 6238 (Apêndice B) e do RFC 4648
//! estão nos testes deste ficheiro.
//!
//! SHA-1 é usado de propósito, e não por descuido: é o que o RFC 6238 define por
//! omissão e o único que todos os autenticadores (Google, Aegis, 1Password,
//! Authy) suportam. O HMAC-SHA-1 continua sólido para autenticação de mensagens;
//! as fraquezas conhecidas do SHA-1 são de colisão, que não se aplicam aqui.

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use sha1::Sha1;
use uuid::Uuid;

pub use super::api_key::RepositoryError;
use super::factors::Factors;

type HmacSha1 = Hmac<Sha1>;

/// Passo temporal do RFC 6238. 30 s é o que todos os autenticadores assumem.
pub const STEP_SECS: u64 = 30;
/// Dígitos do código. 6 é o universal.
pub const DIGITS: u32 = 6;
/// Passos aceites para cada lado do instante actual.
///
/// Um passo (±30 s) e não mais: cada passo extra multiplica por três a janela
/// de adivinhação de um código de seis dígitos, e o relógio de um telemóvel
/// moderno não anda mais desalinhado do que isso.
pub const SKEW_STEPS: i64 = 1;

// ---------------------------------------------------------------------------
//  base32 (RFC 4648, sem padding) — é o que os autenticadores leem
// ---------------------------------------------------------------------------

const ALFABETO: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32_encode(dados: &[u8]) -> String {
    let mut saida = String::new();
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for &b in dados {
        buffer = (buffer << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            saida.push(ALFABETO[((buffer >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        saida.push(ALFABETO[((buffer << (5 - bits)) & 0x1f) as usize] as char);
    }
    saida
}

pub fn base32_decode(texto: &str) -> Option<Vec<u8>> {
    let mut saida = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for c in texto.chars().filter(|c| *c != '=' && !c.is_whitespace()) {
        let v = ALFABETO
            .iter()
            .position(|&a| a == c.to_ascii_uppercase() as u8)? as u32;
        buffer = (buffer << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            saida.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(saida)
}

// ---------------------------------------------------------------------------
//  TOTP
// ---------------------------------------------------------------------------

/// HOTP do RFC 4226: HMAC-SHA-1 do contador, com truncagem dinâmica.
fn hotp(segredo: &[u8], contador: u64, digitos: u32) -> String {
    let mut mac = HmacSha1::new_from_slice(segredo).expect("HMAC aceita qualquer tamanho de chave");
    mac.update(&contador.to_be_bytes());
    let etiqueta = mac.finalize().into_bytes();
    // Truncagem dinâmica (RFC 4226 §5.3): o nibble baixo do último byte diz por
    // onde cortar; o bit alto é limpo para o número ser sempre positivo.
    let deslocamento = (etiqueta[19] & 0x0f) as usize;
    let binario = ((etiqueta[deslocamento] as u32 & 0x7f) << 24)
        | ((etiqueta[deslocamento + 1] as u32) << 16)
        | ((etiqueta[deslocamento + 2] as u32) << 8)
        | (etiqueta[deslocamento + 3] as u32);
    let modulo = 10u32.pow(digitos);
    format!("{:0largura$}", binario % modulo, largura = digitos as usize)
}

/// TOTP (RFC 6238): HOTP com o contador = tempo unix dividido pelo passo.
pub fn totp(segredo: &[u8], instante: u64, passo: u64, digitos: u32) -> String {
    hotp(segredo, instante / passo, digitos)
}

/// Diz a que passo temporal pertence um código, aceitando `SKEW_STEPS` passos para cada lado.
///
/// A comparação é de tempo constante. Um `==` de `String` sai no primeiro byte
/// diferente, e isso chega para distinguir «o primeiro dígito está certo» —
/// numa rede rápida, seis dígitos caem em muito menos tentativas do que o
/// milhão que deviam custar.
///
/// Devolver o passo, e não só «válido», não é cosmético: custou o R117. O anti-replay guarda o último
/// passo usado e exige que o seguinte AVANCE. Enquanto o passo era lido do
/// relógio (`agora / STEP_SECS`) em vez de vir do código, um código do passo N
/// apresentado já dentro do passo N+1 — coisa que o `SKEW_STEPS` aceita de
/// propósito, para tolerar relógios dessincronizados — registava `last_step =
/// N+1` e passava a barreira `N < N+1`. Ou seja: o código continuava a servir
/// **depois** da sua própria janela, que é exactamente o que o anti-replay
/// existia para impedir.
///
/// Continua sem short-circuit: percorrem-se SEMPRE todos os passos e todos os
/// bytes. O passo encontrado acumula-se com uma máscara em vez de um `if`, para
/// o tempo de resposta não revelar qual deles acertou.
pub fn passo_do_codigo(segredo: &[u8], codigo: &str, agora: u64) -> Option<i64> {
    let codigo = codigo.trim();
    if codigo.len() != DIGITS as usize || !codigo.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let passo_actual = (agora / STEP_SECS) as i64;
    let mut valido = false;
    // `+1` para distinguir «passo 0» de «nenhum»: o passo 0 é um instante real
    // (1970) e um `0` como sentinela confundiria os dois.
    let mut encontrado_mais_um: i64 = 0;
    for d in -SKEW_STEPS..=SKEW_STEPS {
        let passo = (passo_actual + d).max(0);
        // Via `totp` e não `hotp` de propósito: é a mesma função que os
        // vectores do RFC 6238 verificam nos testes, por isso o que se compara
        // aqui é EXACTAMENTE o que ali ficou provado.
        let esperado = totp(segredo, passo as u64 * STEP_SECS, STEP_SECS, DIGITS);
        let bate = igual_em_tempo_constante(esperado.as_bytes(), codigo.as_bytes());
        valido |= bate;
        // Máscara: `0` quando não bate, `-1` (todos os bits) quando bate.
        let mascara = -(bate as i64);
        encontrado_mais_um |= mascara & (passo + 1);
    }
    if valido {
        Some(encontrado_mais_um - 1)
    } else {
        None
    }
}

pub fn igual_em_tempo_constante(a: &[u8], b: &[u8]) -> bool {
    delonix_meet_core::crypto::ct_eq(a, b)
}

/// Segredo novo de 160 bits — o tamanho que o RFC 4226 §4 recomenda para SHA-1.
pub fn segredo_novo() -> Vec<u8> {
    delonix_meet_core::crypto::random_bytes::<20>().to_vec()
}

/// URI `otpauth://` que os autenticadores lêem de um código QR.
///
/// O emissor e a conta são percent-encoded: um email com `+` ou um nome de
/// organização com espaço partiam o URI e o autenticador registava a conta
/// errada — ou nenhuma.
pub fn otpauth_uri(emissor: &str, conta: &str, segredo: &[u8]) -> String {
    let e = percent(emissor);
    let c = percent(conta);
    format!(
        "otpauth://totp/{e}:{c}?secret={}&issuer={e}&algorithm=SHA1&digits={}&period={}",
        base32_encode(segredo),
        DIGITS,
        STEP_SECS
    )
}

fn percent(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Códigos de recuperação: 10 códigos de 10 caracteres, em base32 (sem dígitos
/// ambíguos porque o alfabeto base32 já não tem 0/1/8/9).
pub fn codigos_de_recuperacao() -> Vec<String> {
    (0..10)
        .map(|_| {
            // 7 bytes ⇒ 12 chars base32; corta-se a 10
            let b = delonix_meet_core::crypto::random_bytes::<7>();
            let s = base32_encode(&b);
            format!("{}-{}", &s[..5], &s[5..10])
        })
        .collect()
}

/// A inscrição TOTP de uma conta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Enrollment {
    /// Segredo em base32.
    pub secret: String,
    /// `false`: o autenticador já tem o segredo, falta a prova.
    pub enabled: bool,
}

/// Um código de recuperação por usar.
#[derive(Clone, Debug)]
pub struct BackupCode {
    pub id: i64,
    pub hash: String,
}

#[async_trait]
pub trait MfaRepository: Send + Sync {
    async fn enrollment(&self, user_id: Uuid) -> Result<Option<Enrollment>, RepositoryError>;
    async fn factors(&self, user_id: Uuid) -> Result<Factors, RepositoryError>;
    async fn account_email(&self, user_id: Uuid) -> Result<Option<String>, RepositoryError>;
    /// Grava um segredo por confirmar, no lugar do que houver.
    async fn enroll(&self, user_id: Uuid, secret: &str) -> Result<(), RepositoryError>;
    /// Confirma a inscrição e troca os códigos de recuperação, num só passo.
    async fn activate(
        &self,
        user_id: Uuid,
        step: i64,
        code_hashes: &[String],
    ) -> Result<(), RepositoryError>;
    async fn disable(&self, user_id: Uuid) -> Result<(), RepositoryError>;
    async fn replace_backup_codes(
        &self,
        user_id: Uuid,
        code_hashes: &[String],
    ) -> Result<(), RepositoryError>;
    async fn unused_backup_codes(&self, user_id: Uuid) -> Result<Vec<BackupCode>, RepositoryError>;
    /// Anti-replay: `false` se o passo não avançou. Duas tentativas em paralelo,
    /// só uma recebe `true`.
    async fn advance_step(&self, user_id: Uuid, step: i64) -> Result<bool, RepositoryError>;
    /// `false` se alguém o usou entretanto.
    async fn use_backup_code(&self, code_id: i64) -> Result<bool, RepositoryError>;
}

/// O travão de força bruta desta conta (R131). Só as FALHAS contam.
pub trait AttemptGuard: Send + Sync {
    fn is_blocked(&self, user_id: Uuid) -> bool;
    /// Regista uma falha. `false`: foi a que esgotou a janela.
    fn record_failure(&self, user_id: Uuid) -> bool;
}

/// Alguma organização activa da pessoa exige segundo factor?
#[async_trait]
pub trait MfaPolicy: Send + Sync {
    async fn is_required(&self, user_id: Uuid) -> Result<bool, RepositoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vectores do RFC 4648 §10 — se o base32 estiver errado, o autenticador
    // regista um segredo diferente do nosso e NADA funciona, sem erro visível.
    #[test]
    fn base32_bate_com_os_vectores_do_rfc4648() {
        for (claro, esperado) in [
            ("", ""),
            ("f", "MY"),
            ("fo", "MZXQ"),
            ("foo", "MZXW6"),
            ("foob", "MZXW6YQ"),
            ("fooba", "MZXW6YTB"),
            ("foobar", "MZXW6YTBOI"),
        ] {
            assert_eq!(
                base32_encode(claro.as_bytes()),
                esperado,
                "encode de {claro:?}"
            );
            assert_eq!(
                base32_decode(esperado).unwrap(),
                claro.as_bytes(),
                "decode de {esperado:?}"
            );
        }
    }

    #[test]
    fn base32_ida_e_volta_com_bytes_aleatorios() {
        for _ in 0..50 {
            let s = segredo_novo();
            assert_eq!(base32_decode(&base32_encode(&s)).unwrap(), s);
        }
    }

    // Vectores do RFC 6238 Apêndice B (semente SHA-1 = "12345678901234567890").
    // É a verificação independente que uma implementação de cripto precisa:
    // não prova que o código é bonito, prova que é O ALGORITMO.
    /// O anti-replay guarda o último passo usado. Se esse passo vier do
    /// RELÓGIO e não do CÓDIGO, um código do passo N apresentado já dentro do
    /// passo N+1 — coisa que o `SKEW_STEPS` aceita de propósito — regista N+1 e
    /// passa a barreira `N < N+1`. O código servia depois da sua própria
    /// janela, que é o oposto do que o anti-replay existe para fazer (R117).
    #[test]
    fn o_passo_vem_do_codigo_e_nao_do_relogio() {
        let s = base32_decode("JBSWY3DPEHPK3PXP").unwrap();
        let t = 1_700_000_000u64;
        let passo_n = (t / STEP_SECS) as i64;
        let codigo = totp(&s, t, STEP_SECS, DIGITS);

        // Dentro da sua própria janela: o passo é N.
        assert_eq!(passo_do_codigo(&s, &codigo, t), Some(passo_n));

        // Uma janela DEPOIS, o `SKEW_STEPS` ainda o aceita — e tem de continuar
        // a dizer N. Antes desta correcção dizia N+1, e era isso que o deixava
        // passar duas vezes.
        assert_eq!(
            passo_do_codigo(&s, &codigo, t + STEP_SECS),
            Some(passo_n),
            "o código é do passo N, mesmo apresentado no passo N+1"
        );

        // E uma janela ANTES, pela mesma razão.
        assert_eq!(passo_do_codigo(&s, &codigo, t - STEP_SECS), Some(passo_n));

        // Fora do skew, não é aceite de todo.
        assert_eq!(passo_do_codigo(&s, &codigo, t + 3 * STEP_SECS), None);
    }

    /// O passo 0 é um instante real (1970). Um `0` como sentinela de «não
    /// encontrado» confundiria os dois — daí o `+1` interno.
    #[test]
    fn o_passo_zero_distingue_se_de_nao_encontrado() {
        let s = base32_decode("JBSWY3DPEHPK3PXP").unwrap();
        let codigo = totp(&s, 0, STEP_SECS, DIGITS);
        assert_eq!(passo_do_codigo(&s, &codigo, 0), Some(0));
        // E `None` continua a ser distinguível de `Some(0)`: um código que não
        // bate não devolve o passo zero por acidente.
        assert_eq!(passo_do_codigo(&s, "999999", 0), None);
    }

    #[test]
    fn totp_bate_com_os_vectores_do_rfc6238() {
        let semente = b"12345678901234567890";
        for (instante, esperado8) in [
            (59u64, "94287082"),
            (1_111_111_109, "07081804"),
            (1_111_111_111, "14050471"),
            (1_234_567_890, "89005924"),
            (2_000_000_000, "69279037"),
            (20_000_000_000, "65353130"),
        ] {
            assert_eq!(totp(semente, instante, 30, 8), esperado8, "t={instante}");
            // E a variante de 6 dígitos são os seis últimos do mesmo número.
            assert_eq!(
                totp(semente, instante, 30, 6),
                esperado8[2..],
                "t={instante} (6 díg.)"
            );
        }
    }

    #[test]
    fn verifica_aceita_o_codigo_do_momento() {
        let s = segredo_novo();
        let agora = 1_700_000_000u64;
        let codigo = totp(&s, agora, STEP_SECS, DIGITS);
        assert!(passo_do_codigo(&s, &codigo, agora).is_some());
    }

    #[test]
    fn verifica_tolera_um_passo_de_desalinhamento_e_nao_mais() {
        let s = segredo_novo();
        let agora = 1_700_000_000u64;
        // ±30 s: relógio de telemóvel ligeiramente à frente ou atrás.
        assert!(
            passo_do_codigo(&s, &totp(&s, agora - STEP_SECS, STEP_SECS, DIGITS), agora).is_some()
        );
        assert!(
            passo_do_codigo(&s, &totp(&s, agora + STEP_SECS, STEP_SECS, DIGITS), agora).is_some()
        );
        // ±60 s já não. Cada passo extra multiplica por três a janela de
        // adivinhação de um código de seis dígitos.
        assert!(passo_do_codigo(
            &s,
            &totp(&s, agora - 3 * STEP_SECS, STEP_SECS, DIGITS),
            agora
        )
        .is_none());
        assert!(passo_do_codigo(
            &s,
            &totp(&s, agora + 3 * STEP_SECS, STEP_SECS, DIGITS),
            agora
        )
        .is_none());
    }

    #[test]
    fn verifica_recusa_lixo_sem_sequer_calcular() {
        let s = segredo_novo();
        let agora = 1_700_000_000u64;
        for mau in ["", "12345", "1234567", "abcdef", "12 45 6", "١٢٣٤٥٦"] {
            assert!(passo_do_codigo(&s, mau, agora).is_none(), "aceitou {mau:?}");
        }
    }

    #[test]
    fn verifica_recusa_o_codigo_de_outro_segredo() {
        let agora = 1_700_000_000u64;
        let a = segredo_novo();
        let b = segredo_novo();
        assert!(passo_do_codigo(&a, &totp(&b, agora, STEP_SECS, DIGITS), agora).is_none());
    }

    #[test]
    fn comparacao_em_tempo_constante() {
        assert!(igual_em_tempo_constante(b"123456", b"123456"));
        assert!(!igual_em_tempo_constante(b"123456", b"123457"));
        assert!(!igual_em_tempo_constante(b"123456", b"023456"));
        // Comprimentos diferentes não são iguais — e não estoiram.
        assert!(!igual_em_tempo_constante(b"123456", b"12345"));
        assert!(!igual_em_tempo_constante(b"", b"1"));
    }

    #[test]
    fn o_uri_otpauth_escapa_o_que_partiria_o_registo() {
        let s = base32_decode("MZXW6YTBOI").unwrap();
        let uri = otpauth_uri("Org da Ana & Cia", "ana+teste@exemplo.local", &s);
        // Um `+`, um `&` ou um espaço por escapar registava a conta errada — ou
        // nenhuma — no autenticador, e o utilizador só descobria ao entrar.
        assert!(!uri.contains(' '), "espaço por escapar: {uri}");
        assert!(uri.contains("ana%2Bteste%40exemplo.local"), "{uri}");
        assert!(uri.contains("Org%20da%20Ana%20%26%20Cia"), "{uri}");
        assert!(uri.contains("secret=MZXW6YTBOI"));
        assert!(
            uri.contains("algorithm=SHA1") && uri.contains("digits=6") && uri.contains("period=30")
        );
    }

    #[test]
    fn codigos_de_recuperacao_sao_dez_distintos_e_legiveis() {
        let c = codigos_de_recuperacao();
        assert_eq!(c.len(), 10);
        assert_eq!(c.iter().collect::<std::collections::HashSet<_>>().len(), 10);
        for x in &c {
            assert_eq!(x.len(), 11, "formato XXXXX-XXXXX: {x}");
            assert_eq!(x.chars().nth(5), Some('-'));
            // Sem 0/1/8/9 — o alfabeto base32 não os tem, o que remove a
            // confusão entre 0/O e 1/l na hora de os copiar do papel.
            assert!(
                x.chars()
                    .all(|ch| ch == '-' || ALFABETO.contains(&(ch as u8))),
                "{x}"
            );
        }
    }
}
