-- As organizações NOVAS nascem com a Web Speech do browser proibida.
--
-- A 0127 deu à organização a possibilidade de proibir, com `DEFAULT TRUE` para
-- não mudar as que já existiam. Mas uma organização criada depois herdava o
-- mesmo valor, e o áudio das reuniões dela podia ir para os servidores da
-- Google (Chrome e Edge) sem que ninguém na organização o tivesse escolhido.
--
-- Só muda o valor por omissão: nenhuma linha existente é tocada. Quem quiser
-- continua a poder permitir (`PATCH /api/orgs/{id}`), e fica na auditoria.
ALTER TABLE organizations ALTER COLUMN allow_web_speech SET DEFAULT FALSE;
