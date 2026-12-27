-- Lacuna 7 do Delonix 360 (2026-12-08): o SSO não guardava para onde voltar.
-- Quem abria o link de uma sala sem sessão e entrava pelo IdP acabava na
-- página inicial, sem a sala. O destino (`next`) fica AQUI, na mesma linha do
-- `state`/PKCE do pedido -- nunca num cookie nem num parâmetro do callback que
-- o browser possa trocar -- e só um caminho relativo já validado por
-- `auth::sso_safe_next` chega a esta coluna. NULL = sem destino (o Início).
ALTER TABLE sso_pending_states
    ADD COLUMN next TEXT CHECK (next IS NULL OR (length(next) <= 256 AND left(next, 1) = '/'));
