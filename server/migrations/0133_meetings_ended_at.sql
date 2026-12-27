-- Quando a sala desta reunião ficou vazia pela última vez.
--
-- O `meeting.ended` já se disparava nesse momento, mas não ficava escrito em
-- lado nenhum: quem lê as reuniões pela `/api/v1` (o Delonix 360, que guarda o
-- resumo no Drive do anfitrião) não tinha como saber se a acta que encontrava
-- era a da reunião inteira ou a de quem saiu a meio.
--
-- NULL: ainda não acabou, ou é de antes desta coluna. Fica a hora da última vez
-- que esvaziou: uma sala que volta a ser usada não a apaga.
ALTER TABLE meetings ADD COLUMN IF NOT EXISTS ended_at TIMESTAMPTZ;
