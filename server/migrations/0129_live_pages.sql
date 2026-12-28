-- Páginas de emissão: o link próprio de uma emissão ao vivo, sem YouTube.
--
-- Uma página é persistente e reutilizável: cria-se antes, partilha-se o link, e
-- emite-se nela as vezes que se quiser. O que muda a cada ida para o ar é a
-- `run_id`: dá nome à pasta dos segmentos e entra no URL deles, para que uma
-- cache nunca sirva vídeo de uma emissão anterior.
--
-- «Ao vivo» NÃO é uma coluna. É `ended_at IS NULL` com um `last_seen_at`
-- recente: se o pod morrer a meio, ninguém fica para escrever o fim, e uma
-- coluna de estado mentia para sempre.
CREATE TABLE live_pages (
    id           UUID PRIMARY KEY,
    org_id       UUID NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    -- O endereço público. Único na plataforma e sorteado pelo servidor: numa
    -- página `link`, saber o endereço É a autorização.
    slug         TEXT NOT NULL CHECK (slug ~ '^[0-9a-f]{20}$'),
    title        TEXT NOT NULL CHECK (char_length(title) BETWEEN 1 AND 120),
    visibility   TEXT NOT NULL CHECK (visibility IN ('link', 'organization')),
    created_by   UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    run_id       UUID,
    started_at   TIMESTAMPTZ,
    last_seen_at TIMESTAMPTZ,
    ended_at     TIMESTAMPTZ,
    CONSTRAINT live_pages_slug_key UNIQUE (slug),
    CONSTRAINT live_pages_run_has_start CHECK ((run_id IS NULL) = (started_at IS NULL))
);
CREATE INDEX live_pages_org_page_idx ON live_pages (org_id, created_at, id);
