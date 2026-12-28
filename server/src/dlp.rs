use regex::Regex;
use std::sync::LazyLock;

// Expressões Regulares de Prevenção de Fuga de Dados (DLP)
static CREDIT_CARD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\d[ -]*?){13,16}").unwrap());

static NIF_RE: LazyLock<Regex> = LazyLock::new(|| {
    // Valida padrões parecidos com o NIF Português (9 dígitos)
    Regex::new(r"\b[1-9]\d{8}\b").unwrap()
});

static API_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    // Simula uma chave de API (ex: sk-abcdef1234567890abcdef1234567890)
    Regex::new(r"sk-[a-zA-Z0-9]{32}").unwrap()
});

/// Bilhete de Identidade angolano: 9 dígitos, 2 letras, 3 dígitos. A forma não
/// se confunde com mais nada, por isso vale em todo o texto.
static BI_AO_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b\d{9} ?[A-Z]{2} ?\d{3}\b").unwrap());

/// IBAN angolano (AO + 23 dígitos, com ou sem espaços) e NIB de 21 dígitos.
static IBAN_AO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bAO ?\d{2}(?:[ .-]?\d){21}\b|\b\d{4}[ .]?\d{4}[ .]?\d{11}[ .]?\d{2}\b")
        .unwrap()
});

/// NIF angolano (10 dígitos), só quando o texto diz que é um: dez dígitos soltos
/// podem ser um número de factura.
static NIF_AO_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(nif|contribuinte)((?:[^\d\n]){0,24})\d{10}\b").unwrap());

static EMAIL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b[a-z0-9._%+-]+@[a-z0-9-]+(?:\.[a-z0-9-]+)+\b").unwrap());

/// Telemóvel (9XX XXX XXX) e fixo (2XX XXX XXX) de Angola, com ou sem +244, e
/// qualquer número escrito com indicativo internacional.
static PHONE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:\+|\b00)\d{1,3}(?:[ .-]?\d){7,11}\b|\b[29]\d{2}[ .-]?\d{3}[ .-]?\d{3}\b")
        .unwrap()
});

/// Palavras ofensivas (PT + EN) a mascarar nas legendas/transcrição — lista
/// deliberadamente curta e conservadora (só termos claramente ofensivos), para
/// não censurar palavras legítimas. `(?i)` = case-insensitive; `\b` = fronteira
/// de palavra (não apanha substrings inocentes). Ajustável por org no futuro.
static PROFANITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:merda|caralho|foda(?:-se)?|fode(?:-te)?|cabr[ãa]o|puta|putas|filho da puta|foda|porra|cona|badalhoc[oa]|corno|otári[oa]|fuck(?:ing|ed|er)?|shit|bitch|asshole|bastard|cunt|dick(?:head)?|motherfucker)\b",
    )
    .unwrap()
});

/// Substitui palavras ofensivas por asteriscos do mesmo comprimento
/// (mantém a cadência da frase sem exibir o palavrão).
pub fn mask_profanity(text: &str) -> String {
    PROFANITY_RE
        .replace_all(text, |c: &regex::Captures| "*".repeat(c[0].chars().count()))
        .into_owned()
}

/// Limpeza de legenda/transcrição: censura DLP (PII) + máscara de palavrões.
/// Usar em todo o texto de fala difundido a outros participantes.
pub fn clean_caption(text: &str) -> String {
    mask_profanity(&censor(text))
}

/// O que se tira antes de um texto chegar a um modelo (resumo, acta, «pergunta à
/// reunião»): tudo o que [`censor`] tira, e também e-mails e telefones. Estes
/// ficam no chat e nas legendas, porque as pessoas da sala precisam deles; o
/// modelo não.
pub fn censor_for_model(text: &str) -> String {
    // Telefones antes do NIF português: um telemóvel angolano também tem 9 dígitos.
    // O BI vai primeiro, porque começa por 9 dígitos.
    let safe = BI_AO_RE.replace_all(text, "[BI BLOQUEADO PELO DLP]");
    let safe = IBAN_AO_RE.replace_all(&safe, "[IBAN BLOQUEADO PELO DLP]");
    let safe = NIF_AO_RE.replace_all(&safe, "${1}${2}[NIF BLOQUEADO PELO DLP]");
    let safe = EMAIL_RE.replace_all(&safe, "[EMAIL BLOQUEADO PELO DLP]");
    let safe = PHONE_RE.replace_all(&safe, |c: &regex::Captures<'_>| {
        let m = c.get(0).expect("o grupo 0 existe sempre");
        if e_montante(m.as_str(), &safe[m.end()..]) {
            m.as_str().to_owned()
        } else {
            "[TELEFONE BLOQUEADO PELO DLP]".to_owned()
        }
    });
    censor(&safe)
}

/// «250 000 000 Kz» tem a forma de um telefone fixo. Sem esta distinção, a acta
/// perdia os valores que a reunião decidiu.
fn e_montante(numero: &str, resto: &str) -> bool {
    if numero.starts_with(['+', '0']) {
        return false;
    }
    let digitos: String = numero.chars().filter(char::is_ascii_digit).collect();
    let resto = resto.trim_start().to_lowercase();
    digitos.ends_with("000000")
        || [
            "kz", "kwanza", "aoa", "akz", "usd", "eur", "dólar", "€", "$",
        ]
        .iter()
        .any(|moeda| resto.starts_with(moeda))
}

/// Redige informações sensíveis de um texto.
pub fn censor(text: &str) -> String {
    // Os identificadores angolanos vão antes do cartão: um IBAN tem dígitos que
    // cheguem para parecer um.
    let safe = BI_AO_RE.replace_all(text, "[BI BLOQUEADO PELO DLP]");
    let safe = IBAN_AO_RE.replace_all(&safe, "[IBAN BLOQUEADO PELO DLP]");
    let mut safe = NIF_AO_RE
        .replace_all(&safe, "${1}${2}[NIF BLOQUEADO PELO DLP]")
        .into_owned();

    // Censura Cartão de Crédito
    safe = CREDIT_CARD_RE
        .replace_all(&safe, "[CARTÃO DE CRÉDITO BLOQUEADO PELO DLP]")
        .to_string();

    // Censura NIF
    safe = NIF_RE
        .replace_all(&safe, "[NIF BLOQUEADO PELO DLP]")
        .to_string();

    // Censura Chaves API
    safe = API_KEY_RE
        .replace_all(&safe, "[CHAVE API CENSURADA]")
        .to_string();

    safe
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mask_profanity() {
        assert_eq!(
            mask_profanity("isto é uma merda pegada"),
            "isto é uma ***** pegada"
        );
        assert_eq!(
            mask_profanity("that is pure shit man"),
            "that is pure **** man"
        );
        // Conservador: só palavras isoladas (fronteira \b) — compostos e
        // substrings inocentes NÃO são apanhados (evita falsos positivos).
        assert_eq!(mask_profanity("that is bullshit"), "that is bullshit");
        assert_eq!(
            mask_profanity("a pucará e o cornaça"),
            "a pucará e o cornaça"
        );
        // Case-insensitive:
        assert_eq!(mask_profanity("MERDA total"), "***** total");
    }

    #[test]
    fn test_clean_caption_pii_and_profanity() {
        let out = clean_caption("paga com o cartão 1234 5678 1234 5678 seu merda");
        assert!(out.contains("[CARTÃO DE CRÉDITO BLOQUEADO PELO DLP]"));
        assert!(out.contains("*****") && !out.contains("merda"));
    }

    #[test]
    fn test_censor_credit_card() {
        let input = "O meu cartão é 1234 5678 1234 5678, usa-o bem.";
        let output = censor(input);
        assert_eq!(
            output,
            "O meu cartão é [CARTÃO DE CRÉDITO BLOQUEADO PELO DLP], usa-o bem."
        );
    }

    #[test]
    fn test_censor_nif() {
        let input = "Fatura para o NIF 234567890 por favor.";
        let output = censor(input);
        assert_eq!(
            output,
            "Fatura para o NIF [NIF BLOQUEADO PELO DLP] por favor."
        );
    }

    #[test]
    fn test_censor_api_key() {
        let input = "A chave secreta é sk-abcdef1234567890abcdef1234567890 não partilhes.";
        let output = censor(input);
        assert_eq!(
            output,
            "A chave secreta é [CHAVE API CENSURADA] não partilhes."
        );
    }

    #[test]
    fn identificadores_angolanos_saem_em_todo_o_texto() {
        assert_eq!(
            censor("BI 004512345LA042, NIF: 5417234567"),
            "BI [BI BLOQUEADO PELO DLP], NIF: [NIF BLOQUEADO PELO DLP]"
        );
        assert_eq!(
            censor("IBAN AO06 0040 0000 1234 5678 1017 2 para pagar"),
            "IBAN [IBAN BLOQUEADO PELO DLP] para pagar"
        );
        // Dez dígitos sem o nome ao lado ficam: pode ser uma factura.
        assert_eq!(censor("Factura 2026001234"), "Factura 2026001234");
    }

    #[test]
    fn para_o_modelo_saem_tambem_contactos() {
        let fala = "Liga à Marta: 923 456 789 ou marta.neto@kianda.co.ao, +351 912 345 678";
        let ao_modelo = censor_for_model(fala);
        for dado in ["923 456 789", "marta.neto", "912 345 678"] {
            assert!(
                !ao_modelo.contains(dado),
                "{dado} chegou ao modelo: {ao_modelo}"
            );
        }
        assert!(ao_modelo.contains("Marta"), "o nome fica: não é detectado");
        // No chat e nas legendas o contacto fica: quem está na sala precisa dele.
        assert!(censor(fala).contains("marta.neto@kianda.co.ao"));
        assert_eq!(
            censor_for_model("às 10 horas, 25 pessoas, 12 000 Kz"),
            "às 10 horas, 25 pessoas, 12 000 Kz"
        );
    }

    #[test]
    fn um_montante_nao_e_um_telefone() {
        for fala in [
            "A proposta é de 250 000 000 Kz.",
            "Pagámos 923 456 700 kwanzas em Maio.",
            "São 1 250 000 000 no total.",
        ] {
            assert_eq!(censor_for_model(fala), fala);
        }
        for fala in ["Liga para o 222 123 456", "O número é 923 456 789, Kátia"] {
            assert!(
                censor_for_model(fala).contains("[TELEFONE"),
                "{fala}: {}",
                censor_for_model(fala)
            );
        }
    }

    #[test]
    fn test_no_censorship_needed() {
        let input = "Olá, tudo bem? 12345";
        let output = censor(input);
        assert_eq!(output, "Olá, tudo bem? 12345");
    }
}
