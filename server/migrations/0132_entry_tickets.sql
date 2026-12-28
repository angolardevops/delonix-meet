-- Bilhetes de entrada na sala embebida (ADR-0033).
--
-- Um servidor de confiança (chave `dlx_` com o escopo `entry:issue`) pede um
-- bilhete para UMA pessoa, UMA sala e UMA origem; a página `/embed` troca-o,
-- uma única vez, por um token daquela sala. Só o SHA-256 do bilhete se guarda.
CREATE TABLE entry_tickets (
    token_hash TEXT PRIMARY KEY,
    org_id     UUID NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    room_id    UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    origin     TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    used_at    TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX entry_tickets_expires_idx ON entry_tickets (expires_at);
