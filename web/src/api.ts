import { destinoDoSso, nextDoEndereco } from './ssoDestino'

export interface User {
  id: string
  email: string
  username: string
  locale?: string
}

export interface Room {
  id: string
  code: string
  name: string
  owner_id: string
  topology: string
  waiting_room: boolean
  e2ee: boolean
  /** 'normal' (por defeito) ou 'training' — só treino tem salas de grupo. */
  format?: string
  /** A sala aceita convidados sem conta (passam sempre pela sala de espera). */
  allow_guests?: boolean
  created_at?: string
}

/** Resposta de auth: o refresh token NÃO vem aqui — vive num cookie HttpOnly. */
export interface AuthOk {
  access_token: string
  user: User
}

/** Na sala embebida não há conta: a sessão que este browser tenha no Meet é de outra história. */
const naSalaEmbebida = typeof location !== 'undefined' && location.pathname === '/embed'

let accessToken: string | null = naSalaEmbebida ? null : localStorage.getItem('dx_access')

/** O token da sala embebida (`embebida.ts`). Vive só em memória. */
export function renovarComToken(token: string | null) {
  accessToken = token
}

export function currentUser(): User | null {
  if (naSalaEmbebida) return null
  const raw = localStorage.getItem('dx_user')
  return raw ? JSON.parse(raw) : null
}

function saveSession(t: AuthOk) {
  accessToken = t.access_token
  localStorage.setItem('dx_access', t.access_token)
  localStorage.setItem('dx_user', JSON.stringify(t.user))
}

export function logout() {
  // Web Push (A-03): o browser deixa de avisar esta pessoa ANTES de o token se
  // perder — num browser partilhado, quem entra a seguir não recebe os toques
  // de quem saiu. Best-effort: sem service worker, sem subscrição, nada a fazer.
  const tok = accessToken
  if (tok && typeof navigator !== 'undefined' && 'serviceWorker' in navigator) {
    void navigator.serviceWorker
      .getRegistration()
      .then((reg) => reg?.pushManager.getSubscription())
      .then((sub) => {
        if (!sub) return
        void fetch('/api/users/me/push/subscriptions/unsubscribe', {
          method: 'POST',
          headers: { Authorization: `Bearer ${tok}`, 'Content-Type': 'application/json' },
          body: JSON.stringify({ endpoint: sub.endpoint }),
        }).catch(() => {})
        return sub.unsubscribe()
      })
      .catch(() => {})
  }
  accessToken = null
  localStorage.removeItem('dx_access')
  localStorage.removeItem('dx_user')
  // Revoga o refresh e limpa o cookie no servidor (best-effort).
  void fetch('/api/auth/logout', { method: 'POST', credentials: 'same-origin' }).catch(() => {})
}

/**
 * Erro que CARREGA o estado HTTP. O `request` atirava um `Error` nu, o que
 * obrigava quem apanha a adivinhar pela mensagem — e é dessa adivinha que
 * nascem os bugs do `isAuthFailure` abaixo.
 *
 * Mesmo desenho do `delonix-portal` (src/api/client.ts), de propósito: as duas
 * consolas partilham as armadilhas, e vale a pena partilharem as guardas.
 */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly body: unknown,
    message: string,
  ) {
    super(message)
    this.name = 'ApiError'
  }
}

/**
 * `AbortController.abort()` — mudar de página, desmontar, ou o duplo-efeito do
 * StrictMode em dev — rejeita a promessa do fetch. Isso NÃO é uma falha da API:
 * não pode virar estado de erro na UI, e muito menos logout. Guardar sempre nos
 * `.catch()` de pedidos que levam um `AbortSignal`.
 *
 * No portal isto faltava em ONZE sítios e o sintoma era a consola a saltar para
 * o login sozinha em desenvolvimento.
 */
export function isAbort(e: unknown): boolean {
  return (e as { name?: string } | null)?.name === 'AbortError'
}

/**
 * `true` só quando o servidor RESPONDEU a dizer que a sessão não serve.
 *
 * Separa duas coisas que o `refreshSession` tratava como uma: «não estás
 * autenticado» e «não consegui falar com o servidor». Um gateway a devolver 502,
 * ou um `fetch` que rejeita por rede, não são sessão inválida — e mandar essa
 * pessoa para o login é responder à pergunta errada: ela ESTÁ autenticada, perde
 * o sítio onde estava, e voltar a autenticar-se não resolve nada porque o
 * problema é o transporte.
 */
export function isAuthFailure(e: unknown): boolean {
  // Só o 401. Desde o #90 o servidor responde 403/404 com `code` a quem ESTÁ
  // autenticado mas não pode (ex.: `recording.not_owner`): isso é uma recusa
  // sobre um recurso, não uma sessão inválida, e nunca pode terminar a sessão.
  return e instanceof ApiError && e.status === 401
}

/** Mensagem legível de um erro de API, com recurso ao texto dado. */
export function apiErrorMessage(e: unknown, fallback: string): string {
  if (e instanceof ApiError) {
    const b = e.body as { error?: string; message?: string } | string | null
    if (typeof b === 'string' && b) return b
    if (b && typeof b === 'object') return b.error ?? b.message ?? fallback
  }
  if (e instanceof Error && e.message) return e.message
  return fallback
}

async function request<T>(path: string, options: RequestInit = {}, retry = true): Promise<T> {
  const headers: Record<string, string> = {
    'Content-Type': 'application/json',
    ...(options.headers as Record<string, string>),
  }
  if (accessToken) headers['Authorization'] = `Bearer ${accessToken}`
  const res = await fetch(path, { ...options, headers, credentials: 'same-origin' })
  // 401 + temos utilizador em sessão → tenta renovar via cookie de refresh.
  if (res.status === 401 && retry && !naSalaEmbebida && localStorage.getItem('dx_user')) {
    await refreshSession()
    return request<T>(path, options, false)
  }
  if (!res.ok) {
    const body = await res.json().catch(() => ({ error: res.statusText }))
    throw new ApiError(res.status, body, body?.error ?? res.statusText ?? 'request failed')
  }
  // 204 não tem corpo: `res.json()` rejeitava com SyntaxError e um DELETE bem
  // sucedido chegava a quem chama como falha.
  if (res.status === 204) return undefined as T
  return res.json()
}

/**
 * Renovação em curso, se houver (R98).
 *
 * O servidor **rota** o refresh token: usá-lo revoga-o e emite um par novo.
 * Duas renovações concorrentes mandam o MESMO cookie — a primeira roda-o, a
 * segunda encontra-o revogado, leva 401, e o `refreshSession` faz `logout()`.
 * O utilizador é posto na página de entrada por ter feito duas coisas ao mesmo
 * tempo.
 *
 * E acontece a sério: depois de um F5, várias chamadas partem em paralelo com
 * o token de acesso já expirado e levam 401 quase ao mesmo instante. Numa
 * máquina rápida a primeira renovação acaba antes de a segunda chamada falhar
 * e o defeito não aparece; numa lenta — ou numa rede lenta, que é o caso
 * normal do nosso mercado — sobrepõem-se.
 *
 * Foi assim que apareceu: um teste de reentrada passava aqui e falhava sempre
 * no runner do CI, e o sintoma era o convidado a cair na página de entrada
 * depois de recarregar. Durante seis rondas tratei-o como um problema do
 * ambiente do teste. Era o produto a dizer a verdade.
 *
 * A guarda é uma promessa partilhada: quem chegar enquanto uma renovação
 * decorre espera pela mesma, em vez de começar outra.
 */
let renovacaoEmCurso: Promise<void> | null = null

async function refreshSession(): Promise<void> {
  if (renovacaoEmCurso) return renovacaoEmCurso
  renovacaoEmCurso = renovarUmaVez().finally(() => {
    renovacaoEmCurso = null
  })
  return renovacaoEmCurso
}

async function renovarUmaVez() {
  // Sem corpo: o refresh token vai no cookie HttpOnly (enviado automaticamente).
  const res = await fetch('/api/auth/refresh', { method: 'POST', credentials: 'same-origin' })
  // Só 401 (cookie ausente, revogado ou expirado) e 404 (a conta do token já
  // não existe) são «a sessão não serve» — é o contrato do `POST
  // /api/auth/refresh`. Um 403 é uma recusa, e um 500/502/503 é o servidor com
  // um problema SEU: terminar a sessão aí faz o utilizador perder o sítio onde
  // estava para resolver um problema que não é dele (ver isAuthFailure).
  if (!res.ok && res.status !== 401 && res.status !== 404) {
    throw new ApiError(res.status, null, 'refresh indisponível')
  }
  if (!res.ok) {
    logout()
    // Sessão expirada/inválida (ex.: sessão antiga sem cookie de refresh):
    // avisa a app para mostrar o login limpo, em vez de "unauthorized" numa
    // página meia-carregada.
    window.dispatchEvent(new Event('dx-auth-expired'))
    throw new Error('session expired')
  }
  saveSession(await res.json())
}

/** Registo = criar organização (org-first). O admin fica com o domínio do email. */
export async function registerOrg(orgName: string, email: string, password: string): Promise<User> {
  const t = await request<AuthOk>('/api/auth/register', {
    method: 'POST',
    body: JSON.stringify({ org_name: orgName, email, password }),
  })
  saveSession(t)
  return t.user
}

/** Resultado do login: sessão, ou desafio de segundo factor. */
export type LoginResult =
  | { kind: 'sessao'; user: User }
  | { kind: 'mfa'; mfa_token: string }

/**
 * Com MFA activo, a password **não** produz sessão: o servidor devolve um
 * desafio de 5 minutos e os tokens só saem no `loginMfa`. Quem chama tem de
 * tratar os dois casos — é por isso que o tipo de retorno os distingue em vez
 * de devolver `User | null`, que se ignora sem dar por isso.
 */
export async function login(email: string, password: string): Promise<LoginResult> {
  const t = await request<AuthOk & { mfa_required?: boolean; mfa_token?: string }>('/api/auth/login', {
    method: 'POST',
    body: JSON.stringify({ email, password }),
  })
  if (t.mfa_required && t.mfa_token) return { kind: 'mfa', mfa_token: t.mfa_token }
  saveSession(t)
  return { kind: 'sessao', user: t.user }
}

/** Verifica se o domínio de email tem SSO configurado. */
export interface SsoCheckResult {
  sso_enabled: boolean
  enforce_sso: boolean
}
export async function ssoCheck(domain: string): Promise<SsoCheckResult> {
  const res = await fetch(`/api/auth/sso/discovery?domain=${encodeURIComponent(domain)}`)
  if (!res.ok) return { sso_enabled: false, enforce_sso: false }
  return res.json()
}

/**
 * Redireciona o browser para o IdP OIDC da organização. Com `next` (um link de
 * sala, `/#/r/<código>`), o servidor guarda-o com o pedido e devolve-o no fim
 * do fluxo — ver `ssoDestino.ts`.
 */
export function ssoRedirect(domain: string, next?: string | null) {
  const destino = next ? `&next=${encodeURIComponent(next)}` : ''
  window.location.href = `/api/auth/sso/authorize?domain=${encodeURIComponent(domain)}${destino}`
}

/**
 * Chamado pela rota `#/sso-complete` após o callback do IdP.
 * O access token vem no hash fragment (seguro — não aparece nos logs do servidor).
 * O refresh cookie já foi definido pelo servidor no redirect.
 */
export async function completeSsoLogin(): Promise<User | null> {
  const hash = window.location.hash
  // O destino guardado pelo servidor com o pedido (lacuna 7); sem ele, o Início.
  const destino = destinoDoSso(nextDoEndereco(hash)) ?? '/'
  const match = hash.match(/(?:^|[?&])token=([^&]+)/)
  if (!match) return null
  const token = match[1]
  accessToken = token
  localStorage.setItem('dx_access', token)
  // Buscar os dados do utilizador com o token fresco.
  try {
    const user = await request<User>('/api/users/me')
    localStorage.setItem('dx_user', JSON.stringify(user))
    // Limpar o hash para não expor o token na URL — e ir para onde a pessoa ia.
    window.location.hash = `#${destino}`
    return user
  } catch {
    return null
  }
}

export const createRoom = (
  name: string,
  topology: 'sfu' | 'mesh' = 'sfu',
  waitingRoom = false,
  e2ee = false,
  format: 'normal' | 'training' = 'normal',
) =>
  request<Room>('/api/rooms', {
    method: 'POST',
    body: JSON.stringify({ name, topology, waiting_room: waitingRoom, e2ee, format }),
  })

export const getRoom = (code: string) => request<Room>(`/api/rooms/${code}`)

export interface RoomPage {
  items: Room[]
  next_page_token?: string
}

/** As salas de que sou dono, da mais recente para a mais antiga. */
export const listMyRooms = (signal?: AbortSignal, pageToken?: string, pageSize?: number) => {
  const q = new URLSearchParams()
  if (pageToken) q.set('page_token', pageToken)
  if (pageSize) q.set('page_size', String(pageSize))
  const qs = q.toString()
  return request<RoomPage>(`/api/rooms${qs ? `?${qs}` : ''}`, { signal })
}

/** Liga ou desliga a entrada de convidados sem conta. Só o dono. */
export const patchRoom = (code: string, allowGuests: boolean) =>
  request<Room>(`/api/rooms/${code}`, { method: 'PATCH', body: JSON.stringify({ allow_guests: allowGuests }) })

/**
 * Apaga uma sala. O servidor RECUSA (409) se ela tiver gravações, se estiver
 * marcada numa reunião futura, ou se for a sala pessoal — e diz qual é o caso
 * no `code` do erro.
 */
export const deleteRoom = (code: string) => request<void>(`/api/rooms/${code}`, { method: 'DELETE' })

export const joinRoom = (code: string) =>
  request<{ room: Room; room_token: string; scheduled?: boolean }>(`/api/rooms/${code}/join`, { method: 'POST' })

export const iceServers = () => request<RTCConfiguration>('/api/ice-servers')

export interface ChatHistoryMsg {
  id: string
  user_id: string
  username: string
  message: string
  created_at: string
}

export const roomChatHistory = (code: string) =>
  request<ChatHistoryMsg[]>(`/api/rooms/${code}/messages`)

export interface Recording {
  id: string
  room_id: string
  uploader_id: string
  filename: string
  size_bytes: number
  created_at: string
}

/** Item da biblioteca, com metadados extra. */
export interface RecordingItem extends Recording {
  room_code: string
  uploader_name: string
  owned: boolean
  share_count: number
  /** RBAC: só dono + admins da org podem descarregar (os restantes só reproduzem). */
  can_download: boolean
  /**
   * `ready` = há ficheiro. `failed` = houve tentativa e não há nada.
   * `processing` = o servidor ainda está a compor o ficheiro (não é falha).
   */
  status: 'ready' | 'failed' | string
  /** Causa em linguagem de utilizador, quando falhou. */
  failure_reason: string | null
}

export type RecurrenceFreq = 'daily' | 'weekly' | 'monthly' | 'yearly'

export interface Meeting {
  id: string
  owner_id: string
  owner_name: string
  title: string
  description: string
  kind: 'video' | 'voice'
  starts_at: string
  duration_min: number
  room_code: string | null
  /** `null` enquanto o anfitrião não arrancar (migração 0114). */
  started_at?: string | null
  is_owner: boolean
  minutes?: string
  room_ref?: string | null
  room_name?: string | null
  my_status?: 'owner' | 'pending' | 'accepted' | 'declined'
  recurrence_freq?: RecurrenceFreq | null
  recurrence_interval?: number
  recurrence_parent_id?: string | null
}

export interface MeetingRoom {
  id: string
  org_id: string
  name: string
  location: string
  capacity: number
}

export interface ParticipantConflict {
  user_id: string
  username: string
  meeting_id: string
  /** Vazio quando não participas nessa reunião. */
  meeting_title: string
  starts_at: string
}
export interface RoomConflict {
  meeting_id: string
  /** Vazio quando não participas nessa reunião. */
  meeting_title: string
  starts_at: string
}
export interface Conflicts {
  participants: ParticipantConflict[]
  room: RoomConflict[]
}

export interface InviteeResponse {
  user_id: string
  username: string
  status: 'pending' | 'accepted' | 'declined'
  decline_reason: string
  responded_at: string | null
}

export interface QuarantineRow {
  user_id: string
  username: string
  count: number
}

/**
 * As gravações de uma sala (o painel dentro da reunião), na mesma forma da
 * biblioteca: com `status`, `failure_reason`, `progress_pct` e `can_download`,
 * para o painel não oferecer nada sobre uma gravação sem ficheiro (R59).
 */
export const listRecordings = (code: string) => request<RecordingLibraryItem[]>(`/api/rooms/${code}/recordings`)

export const recordingsLibrary = (signal?: AbortSignal) => request<RecordingItem[]>('/api/recordings', { signal })

export const searchUsers = (q: string) =>
  request<User[]>(`/api/users?q=${encodeURIComponent(q)}`)

/** Atualiza os próprios dados (username, password e/ou locale) e sincroniza o cache local. */
// ---------- MFA (segundo factor por TOTP) ----------

export interface MfaEstado {
  enabled: boolean
  /** Inscrito mas por confirmar: o autenticador já tem o segredo, falta a prova. */
  pending: boolean
  backup_codes_left: number
}

export const mfaEstado = () => request<MfaEstado>('/api/users/me/mfa')

/** Começa a inscrição. Devolve o segredo UMA vez — não há como o reler depois. */
export const mfaInscrever = () =>
  request<{ secret: string; otpauth_uri: string }>('/api/users/me/mfa/enroll', { method: 'POST' })

/** Confirma com um código do autenticador. Devolve os códigos de recuperação,
 *  também UMA vez: a partir daqui só existe o hash deles. */
export const mfaActivar = (code: string) =>
  request<{ backup_codes: string[] }>('/api/users/me/mfa/activate', {
    method: 'POST',
    body: JSON.stringify({ code }),
  })

/** Desactiva. Exige um código válido — de outra forma, uma sessão roubada
 *  bastava para desligar o segundo factor. */
export const mfaDesactivar = (code: string) =>
  request<void>('/api/users/me/mfa/disable', {
    method: 'POST',
    body: JSON.stringify({ code }),
  })

/** Segunda metade do login: troca o desafio + código pelos tokens de sessão. */
export async function loginMfa(mfa_token: string, code: string): Promise<User> {
  const t = await request<AuthOk>('/api/auth/login/mfa', {
    method: 'POST',
    body: JSON.stringify({ mfa_token, code }),
  })
  saveSession(t)
  return t.user
}

export async function updateMe(data: { username?: string; password?: string; current_password?: string; locale?: string }): Promise<User> {
  const user = await request<User>('/api/users/me', { method: 'PATCH', body: JSON.stringify(data) })
  localStorage.setItem('dx_user', JSON.stringify(user))
  return user
}

// ---------- A minha conta: sessões e exportação de dados ----------

export interface AccountSession {
  session_id: string
  user_agent: string | null
  ip_address: string | null
  started_at: string
  last_used_at: string
  current: boolean
}

export const listSessions = () => request<AccountSession[]>('/api/users/me/sessions')

export const revokeSession = (sessionId: string) =>
  request<void>(`/api/users/me/sessions/${encodeURIComponent(sessionId)}`, { method: 'DELETE' })

export interface AccountDataExport {
  generated_at: string
  profile: User
  organizations: { org_id: string; org_name: string; role: string; title: string }[]
  rooms_owned: { id: string; code: string; name: string; created_at: string }[]
  recordings: { id: string; room_id: string; filename: string; size_bytes: number; created_at: string }[]
}

/** Pede os próprios dados e desencadeia o download como ficheiro JSON — o
 *  pedido precisa do Authorization header, por isso não pode ser um simples
 *  link: busca-se o corpo e constrói-se o download no cliente. */
export async function downloadMyData(): Promise<void> {
  const data = await request<AccountDataExport>('/api/users/me/export')
  const blob = new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' })
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = 'delonix-meet-dados.json'
  document.body.appendChild(a)
  a.click()
  a.remove()
  URL.revokeObjectURL(url)
}

export const updateEmployee = (
  orgId: string,
  userId: string,
  data: { role?: string; title?: string; branch_id?: string | null },
) => request<Employee>(`/api/orgs/${orgId}/members/${userId}`, { method: 'PATCH', body: JSON.stringify(data) })

export const shareRecording = (id: string, userId: string) =>
  request(`/api/recordings/${id}/shares`, { method: 'POST', body: JSON.stringify({ user_id: userId }) })

export const listRecordingShares = (id: string) => request<User[]>(`/api/recordings/${id}/shares`)

export const unshareRecording = (id: string, userId: string) =>
  request(`/api/recordings/${id}/shares/${userId}`, { method: 'DELETE' })

export interface ShareLink {
  id: string
  recording_id: string
  token: string
  expires_at: string | null
  created_at: string
}

export const getRecordingLink = (id: string) =>
  request<ShareLink | null>(`/api/recordings/${id}/public-link`)

/** Singleton: `PUT` cria OU substitui o link público (era `POST …/link`). */
export const createRecordingLink = (id: string, opts: { password?: string; expires_at?: string | null }) =>
  request<ShareLink>(`/api/recordings/${id}/public-link`, {
    method: 'PUT',
    body: JSON.stringify(opts),
  })

export const revokeRecordingLink = (id: string) =>
  request(`/api/recordings/${id}/public-link`, { method: 'DELETE' })

export interface PublicShareInfo {
  recording_id: string
  filename: string
  size_bytes: number
  created_at: string
  download_url: string
  has_password: boolean
}

/**
 * A partilha por link. Sem `password` é um `GET`; com ela é um `POST` com a
 * password no CORPO — nunca no URL, que fica escrito nos logs de acesso de
 * todos os proxies pelo caminho. O `download_url` da resposta já traz o passe
 * de leitura que o `<video>` e o download usam.
 */
export async function getPublicShare(token: string, password?: string): Promise<PublicShareInfo> {
  const base = `/api/public/recordings/${encodeURIComponent(token)}`
  const res = password
    ? await fetch(`${base}/access`, {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ password }),
      })
    : await fetch(base, { credentials: 'same-origin' })
  if (!res.ok) {
    const body = await res.json().catch(() => ({ error: res.statusText }))
    throw Object.assign(new Error(body.error ?? 'request failed'), { status: res.status })
  }
  return res.json()
}

export const inviteToRoom = (code: string, targets: string[], kind: 'video' | 'voice' = 'video') =>
  request<{ ringing: string[]; offline: string[] }>(`/api/rooms/${code}/invitations`, {
    method: 'POST',
    body: JSON.stringify({ targets, kind }),
  })

/** «Ligar a…» a partir da sala: um ramal da organização que toca e entra na sala. */
export type DialOutStatus =
  | 'queued' | 'dialing' | 'ringing' | 'in_call' | 'ended' | 'declined' | 'no_answer' | 'failed' | 'cancelled'
export interface DialOut {
  id: string
  room_code: string
  extension_id: string | null
  /** Número curto do ramal, enquanto ele existir. */
  extension: string | null
  display_name: string | null
  status: DialOutStatus
  /** Causa estável quando falhou (`USER_NOT_REGISTERED`, `stale`, `esl_lost`…). */
  failure_code: string | null
  created_at: string
  answered_at: string | null
  ended_at: string | null
  billsec: number | null
}
// `?room=` é a chave de afinidade do balanceador: a sala e a ponte vivem no pod que a serve.
export const createDialOut = (code: string, extensionId: string) =>
  request<DialOut>(`/api/rooms/${code}/dial-outs?room=${encodeURIComponent(code)}`, {
    method: 'POST',
    body: JSON.stringify({ extension_id: extensionId }),
  })
export const listDialOuts = (code: string, signal?: AbortSignal) =>
  request<{ items: DialOut[]; next_page_token: string | null }>(
    `/api/rooms/${code}/dial-outs?room=${encodeURIComponent(code)}&page_size=20`,
    { signal },
  )
export const hangupDialOut = (code: string, id: string) =>
  request<DialOut>(`/api/rooms/${code}/dial-outs/${id}/hangup?room=${encodeURIComponent(code)}`, {
    method: 'POST',
    body: '{}',
  })

export const listMeetings = (signal?: AbortSignal) => request<Meeting[]>('/api/meetings', { signal })

export const createMeeting = (m: {
  title: string
  description?: string
  kind: 'video' | 'voice'
  starts_at: string
  duration_min: number
  invitee_ids: string[]
  /**
   * Endereços de email de convidados SEM conta aqui (no máximo 50). Cada um
   * recebe o seu convite com o `.ics`, e entra pela porta de convidado — nome e
   * sala de espera (R290). O servidor normaliza e valida
   * (`meeting.invalid_external_email`, `meeting.too_many_external_invitees`).
   */
  external_emails?: string[]
  room_ref?: string | null
  recurrence_freq?: RecurrenceFreq | null
  recurrence_interval?: number
  recurrence_until?: string | null
  recurrence_count?: number | null
  recurrence_byday?: string | null
}) => request<Meeting & { conflicts: Conflicts }>('/api/meetings', { method: 'POST', body: JSON.stringify(m) })

export const checkConflicts = (body: {
  starts_at: string
  duration_min: number
  invitee_ids: string[]
  room_ref?: string | null
}) => request<Conflicts>('/api/meetings/check-conflicts', { method: 'POST', body: JSON.stringify(body) })

export const deleteMeeting = (id: string) => request(`/api/meetings/${id}`, { method: 'DELETE' })

/**
 * Remarca uma reunião. Só o anfitrião, e o servidor recusa uma recorrente, uma
 * que já começou e uma hora no passado (`meeting.recurring_unsupported`,
 * `meeting.already_started`, `meeting.starts_in_past`).
 *
 * `duration_min` omisso = mantém a duração que está.
 */
export const rescheduleMeeting = (id: string, body: { starts_at: string; duration_min?: number }) =>
  request<Meeting>(`/api/meetings/${id}/reschedule`, { method: 'POST', body: JSON.stringify(body) })

export const startMeeting = (id: string) =>
  request<{ code: string; kind: 'video' | 'voice' }>(`/api/meetings/${id}/start`, { method: 'POST' })

/** A minha resposta ao convite é singleton: `PUT …/invitees/me` (era `POST …/respond`). */
export const respondMeeting = (id: string, status: 'accepted' | 'declined', reason = '') =>
  request(`/api/meetings/${id}/invitees/me`, { method: 'PUT', body: JSON.stringify({ status, reason }) })

export const meetingInvitees = (id: string) => request<InviteeResponse[]>(`/api/meetings/${id}/invitees`)

export const quarantineAnalytics = (orgId: string, period: 'week' | 'month' | 'quarter' | 'year') =>
  request<QuarantineRow[]>(`/api/orgs/${orgId}/analytics/quarantine?period=${period}`)

export const listMeetingRooms = (orgId: string) => request<MeetingRoom[]>(`/api/orgs/${orgId}/meeting-rooms`)
export const createMeetingRoom = (orgId: string, name: string, location: string, capacity: number) =>
  request<MeetingRoom>(`/api/orgs/${orgId}/meeting-rooms`, {
    method: 'POST',
    body: JSON.stringify({ name, location, capacity }),
  })

/** Acta da sala é singleton: `PUT` (era `POST`). Leitura: `roomNotes`, no MESMO caminho. */
export const saveMinutesByRoom = (code: string, minutes: string, transcript: string) =>
  request(`/api/rooms/${code}/minutes`, { method: 'PUT', body: JSON.stringify({ minutes, transcript }) })

// ---------- Enterprise ----------

export interface OrgSummary {
  id: string
  name: string
  slug: string
  role: 'admin' | 'member'
  member_count: number
  domain?: string
  retention_days?: number
  /** Dias de retenção do chat. `null`/ausente = fica até alguém mandar apagar. */
  chat_retention_days?: number | null
  max_groups?: number | null
  max_rooms?: number | null
  max_meetings?: number | null
  /**
   * A organização permite o motor de voz do BROWSER (a Web Speech, que envia
   * o áudio aos servidores da Google). `false` proíbe-o: o servidor avisa os
   * clientes à entrada da sala e recusa as frases que venham dele.
   *
   * Ausente = um servidor anterior à migração 0127; vale «permite», que é a
   * omissão da coluna.
   */
  allow_web_speech?: boolean
}

export interface WhiteboardMeta {
  id: string
  title: string
  room_code: string
  is_public: boolean
  share_token: string
  created_at: string
}

export const listWhiteboards = (signal?: AbortSignal) => request<WhiteboardMeta[]>('/api/whiteboards', { signal })
export const saveWhiteboard = (title: string, roomCode: string, pngBase64: string) =>
  request<WhiteboardMeta>('/api/whiteboards', {
    method: 'POST',
    body: JSON.stringify({ title, room_code: roomCode, png_base64: pngBase64 }),
  })
export const deleteWhiteboard = (id: string) => request(`/api/whiteboards/${id}`, { method: 'DELETE' })
/** Link público do quadro é singleton: `PUT …/public-link` (era `POST …/share`). */
export const shareWhiteboard = (id: string, isPublic: boolean) =>
  request<WhiteboardMeta>(`/api/whiteboards/${id}/public-link`, {
    method: 'PUT',
    body: JSON.stringify({ public: isPublic }),
  })
export const whiteboardPngUrl = (id: string) => `/api/whiteboards/${id}/image`

// ---------- Diagramas (o modelo EDITÁVEL; o quadro acima é o PNG) ----------

/** O que a lista do servidor devolve — sem o documento. */
export interface DiagramServerSummary {
  id: string
  title: string
  notation: string
  room_code: string
  elements: number
  created_at: string
  updated_at: string
}

export interface DiagramServerDetail extends DiagramServerSummary {
  /** O `DiagramDoc` como o cliente o escreveu. Opaco para o servidor. */
  doc: unknown
}

export interface DiagramSaveBody {
  title: string
  notation: string
  room_code: string
  elements: number
  doc: unknown
  /**
   * O `updated_at` que este browser viu. Com ele, gravar a partir de um estado
   * velho dá `409` em vez de escrever por cima do que outra aba gravou.
   */
  expected_updated_at?: string
}

export const listServerDiagrams = (signal?: AbortSignal) =>
  request<DiagramServerSummary[]>('/api/diagrams', { signal })

export const getServerDiagram = (id: string, signal?: AbortSignal) =>
  request<DiagramServerDetail>(`/api/diagrams/${encodeURIComponent(id)}`, { signal })

export const putServerDiagram = (id: string, body: DiagramSaveBody) =>
  request<DiagramServerSummary>(`/api/diagrams/${encodeURIComponent(id)}`, {
    method: 'PUT',
    body: JSON.stringify(body),
  })

export const deleteServerDiagram = (id: string) =>
  requestEmpty(`/api/diagrams/${encodeURIComponent(id)}`, { method: 'DELETE' })

export interface Webhook {
  id: string
  org_id: string
  kind: 'slack' | 'teams' | 'mattermost' | 'generic'
  url: string
  events: string
  active: boolean
}

// `max_groups`/`max_rooms`/`max_meetings`/`voice_media_backend`/
// `voice_did_model` SAÍRAM deste pedido de propósito (não os acrescentes de
// volta): são o plano que a PLATAFORMA vende, não política de tenant — ver
// `OrgSettingsReq` em `server/src/org.rs`. `OrgSummary` continua a devolvê-los
// para leitura (o cartão de definições mostra-os só como texto).
/**
 * `chatRetentionDays`: dias que o chat das salas fica guardado.
 * **`null` = fica até alguém mandar apagar** (a omissão desde 2026-10-14; antes
 * disso a varredura apagava ao fim do dia). `0` apaga na varredura seguinte, que
 * é o efémero de quem o escolhe.
 */
export const updateOrgSettings = (
  orgId: string,
  domain: string,
  retentionDays: number,
  chatRetentionDays: number | null = null,
  allowWebSpeech?: boolean,
) =>
  request(`/api/orgs/${orgId}`, {
    method: 'PATCH',
    body: JSON.stringify({
      domain,
      retention_days: retentionDays,
      chat_retention_days: chatRetentionDays,
      // Omisso MANTÉM o actual (`COALESCE` no servidor). É por isso que vai
      // como `undefined` e não como `false` por omissão: um formulário que não
      // mostrasse o campo não podia proibir o motor do browser sem querer.
      allow_web_speech: allowWebSpeech,
    }),
  })

/** Busca autenticada de um recurso binário → object URL (para <img>). */
export async function authedBlobUrl(path: string): Promise<string> {
  const res = await fetch(path, {
    headers: accessToken ? { Authorization: `Bearer ${accessToken}` } : {},
  })
  if (!res.ok) throw new Error(`blob ${res.status}`)
  return URL.createObjectURL(await res.blob())
}

export interface ApiKeyInfo {
  id: string
  name: string
  prefix: string
  created_at: string
  last_used_at: string | null
}
export const listApiKeys = (orgId: string) => request<ApiKeyInfo[]>(`/api/orgs/${orgId}/api-keys`)
export const createApiKey = (orgId: string, name: string) =>
  request<{ id: string; name: string; prefix: string; key: string }>(`/api/orgs/${orgId}/api-keys`, {
    method: 'POST',
    body: JSON.stringify({ name }),
  })
export const revokeApiKey = (orgId: string, keyId: string) =>
  request(`/api/orgs/${orgId}/api-keys/${keyId}`, { method: 'DELETE' })

export const listWebhooks = (orgId: string) => request<Webhook[]>(`/api/orgs/${orgId}/webhooks`)
export const createWebhook = (
  orgId: string,
  body: { kind: string; url: string; secret?: string; events?: string },
) => request<Webhook>(`/api/orgs/${orgId}/webhooks`, { method: 'POST', body: JSON.stringify(body) })
export const deleteWebhook = (orgId: string, hookId: string) =>
  request(`/api/orgs/${orgId}/webhooks/${hookId}`, { method: 'DELETE' })
export interface Branch {
  id: string
  org_id: string
  name: string
  location: string
}
/** `phone`/`phone_source`/`can_sms` vêm da extensão de SMS (ADR-0005 §Contactos). */
export interface Employee extends Partial<EmployeeSmsFields> {
  user_id: string
  username: string
  email: string
  role: 'admin' | 'member'
  title: string
  branch_id: string | null
  branch_name: string | null
  last_active?: string | null
}
export interface Group {
  id: string
  org_id: string
  name: string
  member_count: number
}

export interface WeekBucket {
  week_start: string
  count: number
  minutes: number
}
export interface OrgStats {
  meetings_30d: number
  meeting_minutes_30d: number
  active_users_30d: number
  members_total: number
  recordings_total: number
  recordings_bytes: number
  video_30d: number
  voice_30d: number
  avg_duration_min: number
  top_organizers: { username: string; count: number }[]
  meetings_per_week: WeekBucket[]
  quality_samples_30d: number
  avg_rtt_ms: number | null
  avg_loss_pct: number
  pct_good: number
  pct_poor: number
  /** Delonix Call Quality Score médio (0–100). `null` enquanto nenhum cliente
   *  com a versão que o reporta tiver enviado amostras — `null` diz «ainda não
   *  sei», que é diferente de `0`. */
  avg_score: number | null
  pct_low_score: number | null
  /** % de amostras cuja media passou por TURN relay (custo e latência). */
  pct_turn_relay: number | null
  /** % de amostras com o encoder travado por CPU do CLIENTE (não é a rede). */
  pct_cpu_limited: number | null
  meetings_prev_30d: number
  meeting_minutes_prev_30d: number
  active_users_prev_30d: number
}

/** Amostra de qualidade de chamada (QoS) reportada durante a reunião. */
/** Uma amostra de qualidade de chamada (ver `callQuality.ts` e a migração 0034).
 *  Todos os campos além dos três originais são OPCIONAIS do lado do servidor:
 *  um cliente antigo continua a reportar sem eles. */
export interface QosSample {
  rtt_ms: number | null
  loss_pct: number
  up_kbps: number
  down_kbps?: number
  jitter_ms?: number
  /** Delonix Call Quality Score, 0–100. */
  score?: number
  freeze_ms?: number
  concealment_pct?: number
  frames_dropped?: number
  nack?: number
  pli?: number
  fir?: number
  turn_relay?: boolean
  candidate_pair?: string | null
  limited_by?: string | null
}

/** Tempos de estabelecimento de UMA sessão (ver `callTimings.ts`). */
export const postTimings = (code: string, t: import('./callTimings').Tempos) =>
  request(`/api/rooms/${code}/join-timings`, { method: 'POST', body: JSON.stringify(t) })

export const postQos = (code: string, s: QosSample) =>
  request(`/api/rooms/${code}/quality-samples`, { method: 'POST', body: JSON.stringify(s) })

/** Tradução de uma linha de legenda via LLM local (Ollama in-cluster). */
export const translateCaption = (text: string, target: string) =>
  request<{ text: string }>('/api/ai/translations', { method: 'POST', body: JSON.stringify({ text, target }) })

export const myOrgs = (signal?: AbortSignal) => request<OrgSummary[]>('/api/orgs', { signal })
export const orgStats = (orgId: string) => request<OrgStats>(`/api/orgs/${orgId}/stats`)

export interface AuditEntry {
  id: number
  actor: string
  action: string
  target: string
  created_at: string
}
/** Registos de auditoria da organização (só admins). */
/* ---------------- Correio da organização (ADR-0025) ---------------- */

/** O SMTP próprio de uma organização. **Nunca traz a password**, só se existe. */
export interface OrgMailSettings {
  host: string
  port: number
  username: string
  password_configured: boolean
  starttls: boolean
  from_address: string
  /** `false` = guardado mas a dormir; o correio sai pelo relay do operador. */
  enabled: boolean
  updated_by: string | null
  updated_at: string
}

export interface PutOrgMailSettings {
  host: string
  port: number
  username?: string
  /** Omissa = MANTÉM a que está. `''` apaga-a. */
  password?: string
  from_address: string
  starttls: boolean
  /** Obrigatório quando `starttls` é `false`: sem TLS a password viaja à vista. */
  allow_plaintext?: boolean
  enabled: boolean
}

/** `404` quando a organização não configurou SMTP próprio — e aí o correio dela
 *  sai pelo relay do operador. */
export const getOrgMailSettings = (orgId: string, signal?: AbortSignal) =>
  request<OrgMailSettings>(`/api/orgs/${orgId}/mail-settings`, { signal })

export const putOrgMailSettings = (orgId: string, body: PutOrgMailSettings) =>
  request<OrgMailSettings>(`/api/orgs/${orgId}/mail-settings`, {
    method: 'PUT',
    body: JSON.stringify(body),
  })

export const deleteOrgMailSettings = (orgId: string) =>
  request(`/api/orgs/${orgId}/mail-settings`, { method: 'DELETE' })

/** Liga-se ao relay e fala SMTP (autenticação incluída) **sem mandar
 *  mensagem**. `ok: false` com razão é uma resposta, não um erro. */
export const checkOrgMailRelay = (orgId: string) =>
  request<{ ok: boolean; error: string | null }>(`/api/orgs/${orgId}/mail-settings/check`, {
    method: 'POST',
  })

export type MailStatus = 'pending' | 'sending' | 'sent' | 'failed'

/** Uma mensagem da caixa de saída. **Sem corpo**: o de um convite leva o token. */
export interface MailMessage {
  id: string
  purpose: string
  to_address: string
  subject: string
  status: MailStatus
  attempt: number
  /** A razão da última falha — é para isto que a listagem serve. */
  error: string | null
  retry_at: string | null
  created_at: string
  sent_at: string | null
}

export const listOrgMailMessages = (
  orgId: string,
  f: { status?: MailStatus; purpose?: string } & PageParams = {},
  signal?: AbortSignal,
) => {
  const q = new URLSearchParams()
  if (f.status) q.set('status', f.status)
  if (f.purpose) q.set('purpose', f.purpose)
  if (f.page_size) q.set('page_size', String(f.page_size))
  if (f.page_token) q.set('page_token', f.page_token)
  const s = q.toString()
  return request<Page<MailMessage>>(`/api/orgs/${orgId}/mail-messages${s ? `?${s}` : ''}`, { signal })
}

export const listAudit = (orgId: string, limit = 100) =>
  request<AuditEntry[]>(`/api/orgs/${orgId}/audit-events?limit=${limit}`)
export const createOrg = (name: string) =>
  request<OrgSummary>('/api/orgs', { method: 'POST', body: JSON.stringify({ name }) })
export const listBranches = (orgId: string) => request<Branch[]>(`/api/orgs/${orgId}/branches`)
export const createBranch = (orgId: string, name: string, location: string) =>
  request<Branch>(`/api/orgs/${orgId}/branches`, { method: 'POST', body: JSON.stringify({ name, location }) })
export const listEmployees = (orgId: string) => request<Employee[]>(`/api/orgs/${orgId}/members`)
export const addEmployee = (
  orgId: string,
  body: { email: string; username?: string; password?: string; title?: string; role?: string; branch_id?: string },
) => request<Employee>(`/api/orgs/${orgId}/members`, { method: 'POST', body: JSON.stringify(body) })
export const removeEmployee = (orgId: string, userId: string) =>
  request(`/api/orgs/${orgId}/members/${userId}`, { method: 'DELETE' })

// ---------- Papéis, capacidades, aprovações e convites (ADR-0008) ----------
//
// O servidor é a fonte de verdade: o catálogo de capacidades é FECHADO e cada
// uma diz se é imposta (`enforced`) — uma não imposta só aceita o valor por
// omissão e a UI mostra-a bloqueada. Sem SMTP: um convite devolve o link UMA
// vez (`token`), e a UI entrega-o (ver InviteDialog.tsx).

export type CapabilityValue = 'allow' | 'deny' | 'inherit' | 'requires_approval'

export interface CapabilityItem {
  code: string
  label: string
  hint: string
  group: string
  group_label: string
  enforced: boolean
  enforced_at: string[]
  system_only: boolean
  approval_supported: boolean
}
export interface CapabilityCatalog {
  catalog_version: number
  items: CapabilityItem[]
  values: string[]
}
export const capabilityCatalog = () => request<CapabilityCatalog>('/api/capabilities')

export interface OrgRole {
  id: string
  key?: string | null
  name: string
  description: string
  system: boolean
  member_count: number
  inherits_from?: string | null
  scope: { kind: string; department_id?: string | null; department_name?: string | null }
  updated_at: string
}
export interface SodWarning {
  code: string
  rule_id: string
  rule_name: string
}
export interface OrgPage<T> {
  items: T[]
  next_page_token?: string | null
}
export const listOrgRoles = (orgId: string, signal?: AbortSignal) =>
  request<OrgPage<OrgRole>>(`/api/orgs/${orgId}/roles?page_size=100`, { signal })

export const createOrgRole = (orgId: string, data: { name: string; description?: string; inherits_from?: string | null }) =>
  request<OrgRole & { warnings: SodWarning[] }>(`/api/orgs/${orgId}/roles`, { method: 'POST', body: JSON.stringify(data) })

export const updateOrgRole = (
  orgId: string,
  roleId: string,
  data: { name?: string; description?: string; inherits_from?: string | null },
) => request<OrgRole & { warnings: SodWarning[] }>(`/api/orgs/${orgId}/roles/${roleId}`, { method: 'PATCH', body: JSON.stringify(data) })

/** `reassign_to` só é preciso quando há pessoas com o papel (`role.reassignment_required`). */
export const deleteOrgRole = (orgId: string, roleId: string, reassignTo?: string) =>
  request<void>(`/api/orgs/${orgId}/roles/${roleId}${reassignTo ? `?reassign_to=${encodeURIComponent(reassignTo)}` : ''}`, {
    method: 'DELETE',
  })

export const duplicateOrgRole = (orgId: string, roleId: string, name?: string) =>
  request<OrgRole & { warnings: SodWarning[] }>(`/api/orgs/${orgId}/roles/${roleId}/duplicate`, {
    method: 'POST',
    body: JSON.stringify(name ? { name } : {}),
  })

export interface RoleCapabilityRow {
  capability: string
  value: CapabilityValue
  locked: boolean
  locked_reason?: string | null
  organization: string
  own_department: string
}
export interface RoleCapabilities {
  role_id: string
  catalog_version: number
  items: RoleCapabilityRow[]
  warnings: SodWarning[]
}
export const roleCapabilities = (orgId: string, roleId: string, signal?: AbortSignal) =>
  request<RoleCapabilities>(`/api/orgs/${orgId}/roles/${roleId}/capabilities`, { signal })

export const putRoleCapabilities = (orgId: string, roleId: string, values: Record<string, CapabilityValue>) =>
  request<RoleCapabilities>(`/api/orgs/${orgId}/roles/${roleId}/capabilities`, {
    method: 'PUT',
    body: JSON.stringify({ values }),
  })

export interface PermissionMatrix {
  catalog_version: number
  member_total: number
  roles: { id: string; key?: string | null; name: string; member_count: number }[]
  rows: {
    capability: string
    label: string
    group: string
    group_label: string
    hint: string
    enforced: boolean
    values: Record<string, string>
    effective: Record<string, string>
  }[]
}
export const permissionMatrix = (orgId: string, signal?: AbortSignal) =>
  request<PermissionMatrix>(`/api/orgs/${orgId}/permission-matrix`, { signal })

export const assignOrgRole = (orgId: string, userId: string, roleId: string) =>
  request<{ changed: boolean }>(`/api/orgs/${orgId}/members/${userId}/role`, {
    method: 'PUT',
    body: JSON.stringify({ role_id: roleId }),
  })

/** Pedidos de aprovação: uma capacidade `requires_approval` cria um pedido em vez de executar. */
export interface ApprovalRequest {
  id: string
  org_id: string
  requester_id: string
  requester_name: string
  capability: string
  action: string
  status: string
  reason: string
  target: Record<string, unknown>
  created_at: string
  expires_at: string
  decided_at?: string | null
}
export const listApprovalRequests = (orgId: string, status = 'pending', signal?: AbortSignal) =>
  request<OrgPage<ApprovalRequest>>(`/api/orgs/${orgId}/approval-requests?status=${encodeURIComponent(status)}&page_size=100`, { signal })

export const decideApprovalRequest = (orgId: string, requestId: string, approve: boolean, reason?: string) =>
  request<ApprovalRequest>(`/api/orgs/${orgId}/approval-requests/${requestId}/${approve ? 'approve' : 'reject'}`, {
    method: 'POST',
    body: JSON.stringify(reason ? { reason } : {}),
  })

export interface OrgInvitation {
  id: string
  org_id: string
  email: string
  role_id: string
  role_name: string
  department_name?: string | null
  external: boolean
  status: string
  expires_at: string
  created_at: string
  delivery: string
}
export interface OrgInvitationWithToken extends OrgInvitation {
  token: string
}
export const listInvitations = (orgId: string, status = 'pending', signal?: AbortSignal) =>
  request<OrgPage<OrgInvitation>>(`/api/orgs/${orgId}/invitations?status=${encodeURIComponent(status)}&page_size=100`, { signal })

export const createInvitation = (orgId: string, data: { email: string; role_id: string; expires_in_hours?: number }) =>
  request<OrgInvitationWithToken>(`/api/orgs/${orgId}/invitations`, {
    method: 'POST',
    body: JSON.stringify({ ...data, delivery: 'manual' }),
  })

export const resendInvitation = (orgId: string, invitationId: string) =>
  request<OrgInvitationWithToken>(`/api/orgs/${orgId}/invitations/${invitationId}/resend`, { method: 'POST' })

export const revokeInvitation = (orgId: string, invitationId: string) =>
  request<void>(`/api/orgs/${orgId}/invitations/${invitationId}`, { method: 'DELETE' })

/** O link que o admin copia: o token só existe na resposta que o criou. */
export const invitationLink = (token: string) => `${location.origin}${location.pathname}#/invite/${token}`

/** Reposição de password emitida por um administrador (#288). O `token` vem
 *  UMA só vez, nesta resposta; a base guarda só o hash. */
export interface IssuedPasswordReset {
  id: string
  user_id: string
  expires_at: string
  token: string
  delivery_channel: string
}

export const issuePasswordReset = (orgId: string, userId: string) =>
  request<IssuedPasswordReset>(`/api/orgs/${orgId}/users/${userId}/password-reset`, { method: 'POST', body: '{}' })

/** O link que o administrador entrega: abre a mesma página pública da
 *  reposição por email (`#/repor-password`). O token vai no FRAGMENTO. */
export const passwordResetLink = (token: string) =>
  `${location.origin}${location.pathname}#/repor-password?token=${token}`

/** Quem tem sessão aceita o convite (o token é a credencial, de uso único). */
export const acceptInvitation = (token: string) =>
  request<{ org_id: string; role_id: string; access_expires_at?: string | null }>('/api/invitations/accept', {
    method: 'POST',
    body: JSON.stringify({ token }),
  })

// ---------- Prova do endereço de email (D7, migração 0111) ----------
// O token NUNCA vem nestas respostas: só vai no email. Devolvê-lo provaria a
// sessão de quem pede, não o endereço.

export interface EmailVerificationStatus {
  status: 'verified' | 'pending' | 'unverified' | 'sent'
  email: string
  expires_at?: string
}

export const emailVerificationStatus = () =>
  request<EmailVerificationStatus>('/api/users/me/email-verification')

export const requestEmailVerification = () =>
  request<EmailVerificationStatus>('/api/users/me/email-verification', { method: 'POST', body: '{}' })

/** Pública: o link do email pode abrir-se noutro aparelho, sem sessão. */
export const acceptEmailVerification = (token: string) =>
  request<{ email: string; verified_at: string }>('/api/email-verifications/accept', {
    method: 'POST',
    body: JSON.stringify({ token }),
  })

// ---------- Reposição de password pela própria pessoa (E3, migração 0112) ----------

/** Pública. Responde o MESMO para qualquer endereço: só sai um email para uma
 *  conta com o endereço provado, e a resposta não diz se foi o caso. */
export const requestPasswordRecovery = (email: string) =>
  request<{ status: 'accepted' }>('/api/password-resets/request', {
    method: 'POST',
    body: JSON.stringify({ email }),
  })

/** Pública: quem a usa está fora da conta. Termina TODAS as sessões. */
export const acceptPasswordReset = (token: string, password: string) =>
  request<{ sessions_revoked: number }>('/api/password-resets/accept', {
    method: 'POST',
    body: JSON.stringify({ token, password }),
  })

export interface DirectoryEntry {
  id: string
  kind: string
  name: string
  email: string
  status: string
  role_id: string
  role_name: string
  user_id?: string | null
  suspension_reason?: string | null
}
export const listDirectory = (orgId: string, filters?: string, signal?: AbortSignal) =>
  request<{ items: DirectoryEntry[]; total: number }>(
    `/api/orgs/${orgId}/users?page_size=100${filters ? `&filters=${encodeURIComponent(filters)}` : ''}`,
    { signal },
  )

export interface BulkActionResult {
  action: string
  succeeded: number
  failed: number
  results: { id: string; ok: boolean; changed: boolean; code?: string | null; message?: string | null }[]
}
export const bulkUserAction = (
  orgId: string,
  data: { action: 'suspend' | 'reactivate' | 'change_role'; user_ids: string[]; role_id?: string },
) => request<BulkActionResult>(`/api/orgs/${orgId}/users/bulk-actions`, { method: 'POST', body: JSON.stringify(data) })

export interface ImportReport {
  dry_run: boolean
  invited: number
  updated: number
  unchanged: number
  errors: number
  lines: { line: number; email: string; outcome: string; message?: string | null; token?: string | null }[]
}
/** `csv` é o texto do ficheiro; `dry_run` valida sem gravar. */
export const importUsersCsv = (orgId: string, csv: string, dryRun: boolean) =>
  request<ImportReport>(`/api/orgs/${orgId}/users/imports`, { method: 'POST', body: JSON.stringify({ csv, dry_run: dryRun }) })

export const listGroups = (orgId: string) => request<Group[]>(`/api/orgs/${orgId}/groups`)
export const createGroup = (orgId: string, name: string, memberIds: string[]) =>
  request<Group>(`/api/orgs/${orgId}/groups`, { method: 'POST', body: JSON.stringify({ name, member_ids: memberIds }) })

// ---------- Integração Odoo (nk_delonix_meet) ----------

export interface OdooConfig {
  org_id: string
  odoo_enabled: boolean
  odoo_url: string | null
  odoo_db: string | null
  odoo_token_prefix: string | null
  odoo_admin_id: string | null
  odoo_synced_at: string | null
}

export interface OdooConfigSaveReq {
  odoo_enabled: boolean
  odoo_url: string | null
  odoo_db: string | null
}

export const getOdooConfig = (orgId: string) =>
  request<OdooConfig>(`/api/orgs/${orgId}/integrations/odoo`)

export const saveOdooConfig = (orgId: string, cfg: OdooConfigSaveReq) =>
  request<OdooConfig>(`/api/orgs/${orgId}/integrations/odoo`, {
    method: 'PUT',
    body: JSON.stringify(cfg),
  })

export const rotateOdooToken = (orgId: string) =>
  request<{ token: string; prefix: string }>(`/api/orgs/${orgId}/integrations/odoo/rotate-token`, {
    method: 'POST',
  })

/** Configurações públicas da plataforma (sem autenticação). */
export interface PlatformSettings {
  hide_org_creation: boolean
  hide_sso_button: boolean
}
export const getPlatformSettings = () =>
  fetch('/api/public/settings').then((r) => r.json() as Promise<PlatformSettings>)

// ---------- Platform storage ----------

/** Objectos (MinIO/S3) como o servidor os vê no AMBIENTE — nunca as chaves. */
export interface ObjectStoreView {
  endpoint: string
  bucket: string
  region: string
  /** Hoje `false`: as gravações continuam em disco (ADR-0020). */
  used_for_recordings: boolean
}

export interface StorageConfig {
  storage_type: 'local' | 'nfs' | 'webdav'
  nfs_server: string | null
  nfs_path: string | null
  webdav_url: string | null
  webdav_user: string | null
  webdav_password_set: boolean
  webdav_path: string
  /** Ausente quando o servidor não tem `OBJECT_STORE_*` configurado. */
  object_store?: ObjectStoreView | null
}

export interface StorageConfigSaveReq {
  storage_type: string
  nfs_server?: string
  nfs_path?: string
  webdav_url?: string
  webdav_user?: string
  webdav_password?: string
  webdav_path?: string
}

export const getPlatformStorage = () =>
  request<StorageConfig>('/api/operator/v1/storage')

export const savePlatformStorage = (cfg: StorageConfigSaveReq) =>
  request<StorageConfig>('/api/operator/v1/storage', {
    method: 'PUT',
    body: JSON.stringify(cfg),
  })

export const testPlatformStorage = () =>
  request<{ ok: boolean; type: string; message: string }>('/api/operator/v1/storage/test', {
    method: 'POST',
  })

export function accessTokenValue(): string | null {
  return accessToken
}

/**
 * Tenta renovar a sessão via refresh cookie. Devolve `true` em caso de
 * sucesso, `false` se a sessão expirou (utilizador deve fazer login de novo).
 * Usado pelo cliente de presença antes de cada reconexão WebSocket —
 * o token de acesso tem 15 min de TTL e o WS não passa por `request()`.
 */
export async function tryRefreshToken(): Promise<boolean> {
  try {
    await refreshSession()
    return true
  } catch {
    return false
  }
}

export const ackMissedCalls = () => request('/api/users/me/missed-calls/acknowledge', { method: 'POST' })

export async function uploadRecording(code: string, blob: Blob, name: string): Promise<Recording> {
  const res = await fetch(`/api/rooms/${code}/recordings?name=${encodeURIComponent(name)}`, {
    method: 'POST',
    headers: authHeader(),
    body: blob,
  })
  if (!res.ok) throw new Error('upload failed')
  return res.json()
}

export interface RoomNotes {
  title: string
  minutes: string
  transcript: string
}
export const roomNotes = (code: string) => request<RoomNotes>(`/api/rooms/${code}/minutes`)

/** URL de objeto para reproduzir a gravação inline (o <video> não envia Bearer). */
export async function recordingObjectUrl(rec: Recording): Promise<string> {
  const res = await fetch(`/api/recordings/${rec.id}/content`, { headers: authHeader() })
  if (!res.ok) throw new Error('failed to load recording')
  return URL.createObjectURL(await res.blob())
}

export async function downloadMeetingIcs(id: string, title: string): Promise<void> {
  const res = await fetch(`/api/meetings/${id}/calendar.ics`, { headers: authHeader() })
  if (!res.ok) throw new Error('ics failed')
  const url = URL.createObjectURL(await res.blob())
  const el = document.createElement('a')
  el.href = url
  el.download = `${title.replace(/[^\w\- ]+/g, '')}.ics`
  el.click()
  URL.revokeObjectURL(url)
}

export async function downloadRecording(rec: Recording): Promise<void> {
  // ?dl=1 → o servidor exige a permissão de download (RBAC: dono + admin da org).
  const res = await fetch(`/api/recordings/${rec.id}/content?dl=1`, { headers: authHeader() })
  if (res.status === 401 || res.status === 403) throw new Error('Sem permissão para descarregar')
  if (!res.ok) throw new Error('download failed')
  const url = URL.createObjectURL(await res.blob())
  const a = document.createElement('a')
  a.href = url
  a.download = rec.filename
  a.click()
  URL.revokeObjectURL(url)
}

/** Web Push (A-03, ADR-0032): se a instalação o tem ligado, e a chave pública VAPID. */
export interface PushStatus {
  enabled: boolean
  public_key: string | null
  /** Quantos browsers desta pessoa estão subscritos. */
  subscriptions: number
}

export const pushStatus = () => request<PushStatus>('/api/users/me/push')

/** Regista a subscrição deste browser (a forma de `PushSubscription.toJSON()`). */
export const subscribePush = (sub: PushSubscriptionJSON) =>
  request<{ id: string }>('/api/users/me/push/subscriptions', { method: 'POST', body: JSON.stringify(sub) })

export const unsubscribePush = (endpoint: string) =>
  requestEmpty('/api/users/me/push/subscriptions/unsubscribe', { method: 'POST', body: JSON.stringify({ endpoint }) })
/** Uma pista por fonte de uma gravação ISO (ADR-0014 §2.3), antes de qualquer mistura. */
export interface RecordingTrack {
  id: string
  /** `video` (câmara), `screen` (ecrã partilhado), `audio` (microfone), `screen-audio` (som do ecrã). */
  kind: string
  size_bytes: number
  /** Onde a pista começa na linha do tempo da gravação. */
  starts_at_ms: number
  /** O número da câmara no estúdio (1–16), quando se soube resolver. */
  source_number: number | null
  source_label: string | null
  publisher_id: string
}

export const recordingTracks = (id: string, signal?: AbortSignal) =>
  request<{ items: RecordingTrack[] }>(`/api/recordings/${id}/tracks`, { signal })

/**
 * Descarrega uma pista. O nome vem do `Content-Disposition` do servidor — é
 * ele que sabe a extensão (`.ivf` no vídeo, `.ogg` no áudio). Um 403 é a falta
 * da permissão de download, a mesma da gravação composta.
 */
export async function downloadRecordingTrack(recordingId: string, track: RecordingTrack): Promise<void> {
  const res = await fetch(`/api/recordings/${recordingId}/tracks/${track.id}/content`, { headers: authHeader() })
  if (!res.ok) throw new Error(`track download failed: ${res.status}`)
  const disposition = res.headers.get('content-disposition') ?? ''
  const nome = /filename="([^"]+)"/.exec(disposition)?.[1] ?? `pista-${track.id}`
  const url = URL.createObjectURL(await res.blob())
  const a = document.createElement('a')
  a.href = url
  a.download = nome
  a.click()
  URL.revokeObjectURL(url)
}

// ---------- Agenda de reunião ----------

export interface AgendaItem {
  id: string
  meeting_id: string
  position: number
  topic: string
  description: string
  duration_min: number
  done: boolean
  done_at: string | null
  done_by_id: string | null
  created_at: string
}

export async function listAgenda(meetingId: string): Promise<AgendaItem[]> {
  return request<AgendaItem[]>(`/api/meetings/${meetingId}/agenda-items`)
}

export async function addAgendaItem(
  meetingId: string,
  item: { topic: string; description?: string; duration_min?: number },
): Promise<AgendaItem> {
  return request<AgendaItem>(`/api/meetings/${meetingId}/agenda-items`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(item),
  })
}

export async function patchAgendaItem(
  meetingId: string,
  itemId: string,
  patch: { topic?: string; description?: string; duration_min?: number; done?: boolean; position?: number },
): Promise<AgendaItem> {
  return request<AgendaItem>(`/api/meetings/${meetingId}/agenda-items/${itemId}`, {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(patch),
  })
}

export async function deleteAgendaItem(meetingId: string, itemId: string): Promise<void> {
  await request(`/api/meetings/${meetingId}/agenda-items/${itemId}`, { method: 'DELETE' })
}

// ---------- Plano de Ação 5W2H ----------

export interface ActionItem {
  id: string
  plan_id: string
  position: number
  what: string
  when_date: string | null
  where_text: string
  who_id: string | null
  who_name: string
  why: string
  how: string
  resources: string
  /** 'todo' = A SER FEITO | 'doing' = EM ANDAMENTO | 'done' = REALIZADO */
  status: 'todo' | 'doing' | 'done'
  created_at: string
  updated_at: string
}

export interface ActionPlan {
  id: string
  meeting_id: string
  goal: string
  items: ActionItem[]
  created_at: string
}

export async function getActionPlan(meetingId: string): Promise<ActionPlan | null> {
  return request<ActionPlan | null>(`/api/meetings/${meetingId}/action-plan`)
}

export async function upsertActionPlan(meetingId: string, goal: string): Promise<ActionPlan> {
  return request<ActionPlan>(`/api/meetings/${meetingId}/action-plan`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ goal }),
  })
}

export async function addActionItem(
  meetingId: string,
  item: Partial<Omit<ActionItem, 'id' | 'plan_id' | 'created_at' | 'updated_at'>>,
): Promise<ActionItem> {
  return request<ActionItem>(`/api/meetings/${meetingId}/action-plan/items`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(item),
  })
}

/**
 * O item do plano passou a viver debaixo da reunião — e o servidor VERIFICA que
 * o item é dessa reunião (id de outra reunião = 404). Daí o `meetingId` novo.
 */
export async function patchActionItem(
  meetingId: string,
  itemId: string,
  patch: Partial<Omit<ActionItem, 'id' | 'plan_id' | 'created_at' | 'updated_at'>>,
): Promise<ActionItem> {
  return request<ActionItem>(`/api/meetings/${meetingId}/action-plan/items/${itemId}`, {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(patch),
  })
}

export async function deleteActionItem(meetingId: string, itemId: string): Promise<void> {
  await request(`/api/meetings/${meetingId}/action-plan/items/${itemId}`, { method: 'DELETE' })
}

// ---------- SSO Config (admin) ----------

export interface SsoConfig {
  org_id: string
  issuer_url: string
  client_id: string
  enforce_sso: boolean
}

export async function getSsoConfig(orgId: string): Promise<SsoConfig | null> {
  const res = await request<SsoConfig | null>(`/api/orgs/${orgId}/sso`)
  return res
}

export async function saveSsoConfig(
  orgId: string,
  cfg: { issuer_url: string; client_id: string; client_secret: string; enforce_sso: boolean },
): Promise<void> {
  await request(`/api/orgs/${orgId}/sso`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(cfg),
  })
}

export async function deleteSsoConfig(orgId: string): Promise<void> {
  await request(`/api/orgs/${orgId}/sso`, { method: 'DELETE' })
}

function authHeader(): Record<string, string> {
  return accessToken ? { Authorization: `Bearer ${accessToken}` } : {}
}

// ---------- frontend/b1-sala ----------

/** Campos que o histórico de chat passou a trazer (fios e reacções). */
export interface ChatHistoryMsg {
  /** Mensagem a que esta responde (fio), ou `null`. */
  parent_id?: string | null
  /** Contagem de reacções por emoji (`{}` sem reacções). */
  reactions?: Record<string, number>
  /** Conversa directa: a conta que a recebe. `null` = mensagem pública. O
   *  servidor só devolve as directas a quem as enviou e a quem as recebeu. */
  to_user_id?: string | null
  to_username?: string | null
}

/** Quem espera na sala de espera (só dono/co-anfitrião — 403/404 aos outros). */
export interface WaitingPeer {
  peer_id: string
  username: string
  origin?: 'sso' | 'password' | 'guest' | 'pstn' | 'bot'
  title?: string
  /** Convidado SEM conta (`guestJoin`): o nome foi escrito à mão. */
  is_guest?: boolean
  /** Epoch ms de quando começou a esperar. */
  since: number
}

/**
 * Espreitar a sala de espera ANTES de entrar. O `?room=` é a chave de
 * afinidade do balanceador: a fila vive na memória do pod da sala.
 */
export const roomWaiting = (code: string) =>
  request<WaitingPeer[]>(`/api/rooms/${code}/waiting?room=${encodeURIComponent(code)}`)

/** Resultado de uma sondagem de rede contra este servidor. */
export interface NetProbeResult {
  download_bytes: number
  download_ms: number
  /** kbit/s medidos no cliente. */
  download_kbps: number
  upload_bytes: number
  /** Tempo a ler o corpo, medido NO SERVIDOR. */
  upload_server_ms: number
  upload_kbps: number
}

/**
 * Sondagem de descarga e subida (tecto 4 MiB por pedido; 30 sondagens por
 * conta por minuto). `bytes` é por sentido; por omissão 256 KiB.
 */
export async function netProbe(bytes = 256 * 1024, signal?: AbortSignal): Promise<NetProbeResult> {
  const t0 = performance.now()
  const dl = await fetch(`/api/net-probe?bytes=${bytes}`, { headers: authHeader(), cache: 'no-store', signal })
  if (!dl.ok) throw new ApiError(dl.status, null, `net-probe ${dl.status}`)
  const down = await dl.arrayBuffer()
  const downloadMs = Math.max(1, performance.now() - t0)

  const up = await fetch('/api/net-probe', {
    method: 'POST',
    headers: { ...authHeader(), 'Content-Type': 'application/octet-stream' },
    body: new Uint8Array(bytes),
    signal,
  })
  if (!up.ok) throw new ApiError(up.status, null, `net-probe ${up.status}`)
  const r = (await up.json()) as { bytes: number; server_ms: number }
  const serverMs = Math.max(1, r.server_ms)
  return {
    download_bytes: down.byteLength,
    download_ms: downloadMs,
    download_kbps: (down.byteLength * 8) / downloadMs,
    upload_bytes: r.bytes,
    upload_server_ms: r.server_ms,
    upload_kbps: (r.bytes * 8) / serverMs,
  }
}
// ---------- frontend/b1-gravacoes ----------
//
// Contrato das rotas abertas pelo branch `frontend/b1-gravacoes` (migrações
// 0040–0046). Os tipos estendem os que já existem em vez de os alterar, para a
// integração com os outros branches do lote ser trivial.

/** Pedido cuja resposta de sucesso não tem corpo (`204 No Content`). */
async function requestEmpty(path: string, options: RequestInit = {}, retry = true): Promise<void> {
  const headers: Record<string, string> = {
    ...(options.body ? { 'Content-Type': 'application/json' } : {}),
    ...(options.headers as Record<string, string>),
  }
  if (accessToken) headers['Authorization'] = `Bearer ${accessToken}`
  const res = await fetch(path, { ...options, headers, credentials: 'same-origin' })
  if (res.status === 401 && retry && localStorage.getItem('dx_user')) {
    await refreshSession()
    return requestEmpty(path, options, false)
  }
  if (!res.ok) {
    const body = await res.json().catch(() => ({ error: res.statusText }))
    throw new ApiError(res.status, body, body?.error ?? res.statusText ?? 'request failed')
  }
}

export type SessionKind = 'meeting' | 'training' | 'broadcast' | 'hybrid'
export type RecordQuality = '2160p' | '1080p' | '720p' | 'audio'
export type RecordingFileStatus = 'processing' | 'transcribing' | 'ready' | 'failed'
export type TranscriptStatus = 'none' | 'transcribing' | 'ready' | 'failed'

/** Página de uma listagem por cursor (`page_size` ≤ 100, `page_token` opaco). */
export interface Page<T> {
  items: T[]
  next_page_token: string | null
}

export interface PageParams {
  page_size?: number
  page_token?: string | null
}

function pageQuery(p?: PageParams): string {
  const q = new URLSearchParams()
  if (p?.page_size) q.set('page_size', String(p.page_size))
  if (p?.page_token) q.set('page_token', p.page_token)
  const s = q.toString()
  return s ? `?${s}` : ''
}

/** Item da biblioteca com metadados de media, estados, contagens e publicação. */
export interface RecordingLibraryItem extends RecordingItem {
  status: RecordingFileStatus
  /** `status`, com `published` quando está pronta e publicada. */
  state: RecordingFileStatus | 'published'
  progress_pct: number | null
  kind: SessionKind
  /** Medidos com ffprobe; `null` = não foi possível medir (nunca inventado). */
  duration_ms: number | null
  width: number | null
  height: number | null
  fps: number | null
  video_codec: string | null
  audio_codec: string | null
  has_thumbnail: boolean
  transcript_status: TranscriptStatus
  transcript_language: string | null
  transcribed_at: string | null
  chapter_count: number
  comment_count: number
  view_count: number
  participant_count: number
  /** Línguas com legenda publicada. */
  caption_languages: string[]
  description: string
  tags: string[]
  visibility: 'private' | 'org'
  published_at: string | null
  can_manage: boolean
  uploader_org_id: string | null
  uploader_org_name: string | null
  /**
   * Excerto com os termos marcados entre `«` e `»`. Só numa pesquisa (`q`): nas
   * outras listagens o servidor omite o campo (`skip_serializing_if`).
   */
  snippet?: string | null
}

/**
 * Biblioteca com metadados. `q` pesquisa no nome, autor, sala, descrição,
 * etiquetas e na TRANSCRIÇÃO. `scope: 'published'` lista as publicadas que o
 * utilizador vê (incluindo as da organização em que não participou).
 */
export const recordingsLibraryMeta = (
  params: { q?: string; scope?: 'mine' | 'published' } = {},
  signal?: AbortSignal,
) => {
  const q = new URLSearchParams()
  if (params.q) q.set('q', params.q)
  if (params.scope) q.set('scope', params.scope)
  const s = q.toString()
  return request<RecordingLibraryItem[]>(`/api/recordings${s ? `?${s}` : ''}`, { signal })
}

export const recordingDetails = (id: string, signal?: AbortSignal) =>
  request<RecordingLibraryItem>(`/api/recordings/${id}/details`, { signal })

export const updateRecording = (id: string, patch: { filename?: string; description?: string; tags?: string[] }) =>
  request<RecordingLibraryItem>(`/api/recordings/${id}`, { method: 'PATCH', body: JSON.stringify(patch) })

export const publishRecording = (id: string) =>
  request<RecordingLibraryItem>(`/api/recordings/${id}/publish`, {
    method: 'POST',
    body: JSON.stringify({ visibility: 'org' }),
  })

export const unpublishRecording = (id: string) =>
  request<RecordingLibraryItem>(`/api/recordings/${id}/unpublish`, { method: 'POST' })

/** URL de objecto da miniatura (o `<img>` não envia Bearer). Rejeita com 404 se não houver. */
export async function recordingThumbnailUrl(id: string): Promise<string> {
  const res = await fetch(`/api/recordings/${id}/thumbnail`, { headers: authHeader() })
  if (!res.ok) throw new ApiError(res.status, null, 'sem miniatura')
  return URL.createObjectURL(await res.blob())
}

/** Regista uma visualização (uma por pessoa por dia). */
export const recordRecordingView = (id: string) => requestEmpty(`/api/recordings/${id}/views`, { method: 'POST' })

export interface RecordingParticipant {
  user_id: string
  username: string
  joined_at: string
}

export const recordingParticipants = (id: string, page?: PageParams) =>
  request<Page<RecordingParticipant>>(`/api/recordings/${id}/participants${pageQuery(page)}`)

export const roomParticipants = (code: string, page?: PageParams) =>
  request<Page<RecordingParticipant>>(`/api/rooms/${code}/participants${pageQuery(page)}`)

export interface TranscriptSegment {
  start_ms: number
  end_ms: number
  text: string
  confidence: number | null
}

export interface RecordingTranscript {
  recording_id: string
  status: TranscriptStatus
  progress_pct: number | null
  language: string | null
  /** Média de exp(avg_logprob) dos segmentos, 0–1. */
  confidence: number | null
  transcribed_at: string | null
  error: string | null
  text: string
  segments: TranscriptSegment[]
}

export const recordingTranscript = (id: string, signal?: AbortSignal) =>
  request<RecordingTranscript>(`/api/recordings/${id}/transcript`, { signal })

export interface RecordingComment {
  id: string
  recording_id: string
  user_id: string
  username: string
  /** Instante do vídeo; `null` = comentário à gravação inteira. */
  t_ms: number | null
  body: string
  created_at: string
  can_delete: boolean
}

export const recordingComments = (id: string, page?: PageParams) =>
  request<Page<RecordingComment>>(`/api/recordings/${id}/comments${pageQuery(page)}`)

export const addRecordingComment = (id: string, body: string, tMs?: number | null) =>
  request<RecordingComment>(`/api/recordings/${id}/comments`, {
    method: 'POST',
    body: JSON.stringify({ body, t_ms: tMs ?? null }),
  })

export const deleteRecordingComment = (id: string, commentId: string) =>
  requestEmpty(`/api/recordings/${id}/comments/${commentId}`, { method: 'DELETE' })

export interface RecordingChapter {
  id: string
  recording_id: string
  t_ms: number
  title: string
  source: 'auto' | 'manual'
  created_at: string
}

export const recordingChapters = (id: string) => request<RecordingChapter[]>(`/api/recordings/${id}/chapters`)

export const addRecordingChapter = (id: string, tMs: number, title: string) =>
  request<RecordingChapter>(`/api/recordings/${id}/chapters`, {
    method: 'POST',
    body: JSON.stringify({ t_ms: tMs, title }),
  })

export const updateRecordingChapter = (id: string, chapterId: string, patch: { t_ms?: number; title?: string }) =>
  request<RecordingChapter>(`/api/recordings/${id}/chapters/${chapterId}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
  })

export const deleteRecordingChapter = (id: string, chapterId: string) =>
  requestEmpty(`/api/recordings/${id}/chapters/${chapterId}`, { method: 'DELETE' })

/**
 * Gera (ou volta a gerar) os capítulos automáticos pelo LLM local; os manuais
 * ficam. `409` sem transcrição, `503` sem LLM.
 */
export const generateRecordingChapters = (id: string) =>
  request<RecordingChapter[]>(`/api/recordings/${id}/chapters/generate`, { method: 'POST' })

// ---------- IA local no servidor (Ollama) para o Estúdio ----------

/** Estado do LLM local visto pela organização. Sempre 200: o erro vem em `error`. */
export interface StudioAiStatus {
  configured: boolean
  reachable: boolean
  model: string
  model_installed: boolean | null
  error: string | null
}

export const studioAiStatus = (orgId: string, signal?: AbortSignal) =>
  request<StudioAiStatus>(`/api/orgs/${orgId}/ai/status`, { signal })

/**
 * A IA local está realmente utilizável?
 *
 * Os três têm de valer: `configured` (o servidor tem OLLAMA_URL — sem ele a IA
 * está desligada e nem tenta), `reachable` (o Ollama responde) e um modelo
 * instalado. O `model_installed !== false` e não `=== true` de propósito:
 * `null` quer dizer «não se conseguiu saber», e isso não é um «não».
 *
 * Existe para não haver duas versões desta conta: o Estúdio decidia-a numa
 * linha sua e a consola de IA mostrava «activa» em código fixo — que em
 * produção, de 10 a 13 de Outubro de 2026, era falso.
 */
export function studioAiDisponivel(s: StudioAiStatus | null | undefined): boolean {
  return !!s && s.configured && s.reachable && s.model_installed !== false
}

export type StudioAiTask = 'summary' | 'publication' | 'fillers'

export interface StudioAiRequest {
  task: StudioAiTask
  language?: string
  title?: string
  segments: { start_ms: number; end_ms: number; text: string }[]
}

export interface StudioAiSummary {
  summary: string
  chapters: { t_ms: number; title: string }[]
}
export interface StudioAiPublication {
  title: string
  description: string
  tags: string[]
}
export interface StudioAiFillers {
  terms: string[]
}

/**
 * Pede ao LLM local da organização (Ollama, pelo servidor — o browser nunca
 * fala com o Ollama). Nada fica guardado no servidor. `503` com a razão quando
 * o modelo não está disponível; `429` quando a organização já tem um pedido a
 * correr.
 */
export const studioAi = <T,>(orgId: string, body: StudioAiRequest, signal?: AbortSignal) =>
  request<T>(`/api/orgs/${orgId}/ai/suggestions`, { method: 'POST', body: JSON.stringify(body), signal })

export interface RecordingCaption {
  recording_id: string
  lang: string
  source: 'upload' | 'transcript' | 'translation'
  status: 'generating' | 'draft' | 'published' | 'failed'
  progress_pct: number | null
  error: string | null
  created_at: string
  updated_at: string
  published_at: string | null
}

export const recordingCaptions = (id: string) => request<RecordingCaption[]>(`/api/recordings/${id}/captions`)

export const recordingCaption = (id: string, lang: string) =>
  request<RecordingCaption & { vtt: string }>(`/api/recordings/${id}/captions/${lang}`)

/** URL de objecto do VTT para `<track src>` (o elemento não envia Bearer). */
export async function recordingCaptionVttUrl(id: string, lang: string): Promise<string> {
  const res = await fetch(`/api/recordings/${id}/captions/${lang}/vtt`, { headers: authHeader() })
  if (!res.ok) throw new ApiError(res.status, null, 'legenda indisponível')
  return URL.createObjectURL(await res.blob())
}

export const putRecordingCaption = (id: string, lang: string, vtt: string, publish = false) =>
  request<RecordingCaption>(`/api/recordings/${id}/captions/${lang}`, {
    method: 'PUT',
    body: JSON.stringify({ vtt, publish }),
  })

export const setRecordingCaptionStatus = (id: string, lang: string, status: 'draft' | 'published') =>
  request<RecordingCaption>(`/api/recordings/${id}/captions/${lang}`, {
    method: 'PATCH',
    body: JSON.stringify({ status }),
  })

export const deleteRecordingCaption = (id: string, lang: string) =>
  requestEmpty(`/api/recordings/${id}/captions/${lang}`, { method: 'DELETE' })

/**
 * Gera legenda: na língua da transcrição sai já (rascunho); noutra língua é
 * traduzida em segundo plano (`status: 'generating'`, ver `progress_pct`).
 */
export const generateRecordingCaption = (id: string, lang?: string) =>
  request<RecordingCaption>(`/api/recordings/${id}/captions/generate`, {
    method: 'POST',
    body: JSON.stringify(lang ? { lang } : {}),
  })

export interface RecordingUploadResult extends Recording {
  kind: SessionKind
  status: RecordingFileStatus
  duration_ms: number | null
  width: number | null
  height: number | null
  fps: number | null
  video_codec: string | null
  audio_codec: string | null
  has_thumbnail: boolean
}

/** Upload que declara o tipo de sessão (o estúdio envia `broadcast`) e devolve os metadados medidos. */
export async function uploadRecordingWithKind(
  code: string,
  blob: Blob,
  name: string,
  kind?: SessionKind,
): Promise<RecordingUploadResult> {
  const q = new URLSearchParams({ name })
  if (kind) q.set('kind', kind)
  const res = await fetch(`/api/rooms/${code}/recordings?${q}`, {
    method: 'POST',
    headers: authHeader(),
    body: blob,
  })
  if (!res.ok) {
    const body = await res.json().catch(() => ({ error: res.statusText }))
    throw new ApiError(res.status, body, body?.error ?? 'upload failed')
  }
  return res.json()
}

/** Opções de sessão de uma reunião agendada (passadas à sala no arranque). */
export interface MeetingSessionOptions {
  format: SessionKind
  waiting_room: boolean
  auto_record: boolean
  record_quality: RecordQuality
}

export interface MeetingWithOptions extends Omit<Meeting, 'my_status'>, MeetingSessionOptions {
  my_status?: 'owner' | 'pending' | 'accepted' | 'declined' | 'tentative'
  /** Convidados (sem o anfitrião), qualquer que seja a resposta. */
  invitee_count: number
  /** Sistema de origem (`odoo`), ou `null` se criada no Meet. */
  external_source: string | null
}

export const listMeetingsWithOptions = (signal?: AbortSignal) =>
  request<MeetingWithOptions[]>('/api/meetings', { signal })

export const createMeetingWithOptions = (
  m: Parameters<typeof createMeeting>[0] & Partial<MeetingSessionOptions>,
) =>
  request<Meeting & MeetingSessionOptions & { conflicts: Conflicts }>('/api/meetings', {
    method: 'POST',
    body: JSON.stringify(m),
  })

/** Os convidados externos de uma reunião (só o anfitrião). */
export const listExternalInvitees = (id: string) =>
  request<{ email: string; created_at: string }[]>(`/api/meetings/${id}/external-invitees`)

/**
 * Convida um endereço externo para uma reunião que já existe e manda-lhe o
 * convite. `delivery_channel` é `email` ou `manual` (sem relay configurado,
 * quem convida entrega o link à mão).
 */
export const addExternalInvitee = (id: string, email: string) =>
  request<{ email: string; delivery_channel: 'email' | 'manual' }>(
    `/api/meetings/${id}/external-invitees`,
    { method: 'POST', body: JSON.stringify({ email }) },
  )

/** Tira da lista. NÃO desconvida quem já recebeu — impede o próximo convite. */
export const removeExternalInvitee = (id: string, email: string) =>
  request(`/api/meetings/${id}/external-invitees/${encodeURIComponent(email)}`, { method: 'DELETE' })

export const startMeetingWithOptions = (id: string) =>
  request<{ code: string; kind: 'video' | 'voice' } & MeetingSessionOptions>(`/api/meetings/${id}/start`, {
    method: 'POST',
  })

export const respondMeetingStatus = (id: string, status: 'accepted' | 'declined' | 'tentative', reason = '') =>
  request(`/api/meetings/${id}/invitees/me`, { method: 'PUT', body: JSON.stringify({ status, reason }) })

// ---------- frontend/b1-emissao ----------

/**
 * Destino de directo GUARDADO pela organização (`server/src/stream_destinations.rs`,
 * G1 — regras em `delonix_meet_domain::content::stream_destination`).
 *
 * A chave de emissão NÃO vem aqui, nem cifrada: as respostas trazem só
 * `key_prefix` (para a reconhecer) e `has_key`. Para emitir com ele, passa
 * `{ id }` no `Destino` do `studio/directo.ts` — o servidor decifra a chave
 * do lado dele. A chave em claro só volta UMA vez, na criação e na rotação
 * (`StreamDestinationWithKey.stream_key`).
 */
export type StreamKind = 'youtube' | 'facebook' | 'linkedin' | 'rtmp' | 'internal'
export type StreamDestinationState = 'ready' | 'expired' | 'error'

export interface StreamDestination {
  id: string
  org_id: string
  kind: StreamKind
  label: string
  /** URL base, sem a chave. */
  url: string
  /** Primeiros caracteres da chave, para a reconhecer. */
  key_prefix: string
  has_key: boolean
  state: StreamDestinationState
  created_by: string
  created_at: string
  updated_at: string
}

/** Resposta da criação e da rotação: o destino e a chave em claro, uma única vez. */
export interface StreamDestinationWithKey extends StreamDestination {
  stream_key?: string
}

export interface StreamDestinationPage {
  items: StreamDestination[]
  next_page_token?: string
}

export interface StreamDestinationCreate {
  kind: string
  label: string
  url: string
  stream_key?: string
}

/** Omitir um campo mantém-no; a chave só muda por `rotateStreamDestinationKey`. */
export type StreamDestinationPatch = Partial<Pick<StreamDestination, 'label' | 'url' | 'state'>>

/** Lista, paginada, por data de criação (membro da organização). */
export const listStreamDestinations = (
  orgId: string,
  params: { pageSize?: number; pageToken?: string } = {},
  signal?: AbortSignal,
) => {
  const q = new URLSearchParams()
  if (params.pageSize) q.set('page_size', String(params.pageSize))
  if (params.pageToken) q.set('page_token', params.pageToken)
  const qs = q.toString()
  return request<StreamDestinationPage>(
    `/api/orgs/${orgId}/stream-destinations${qs ? `?${qs}` : ''}`,
    { signal },
  )
}

export const getStreamDestination = (orgId: string, id: string, signal?: AbortSignal) =>
  request<StreamDestination>(`/api/orgs/${orgId}/stream-destinations/${id}`, { signal })

/** Cria (administrador). `409` = nome repetido ou tecto; `503` = servidor sem `DATA_ENCRYPTION_KEYS`. */
export const createStreamDestination = (orgId: string, body: StreamDestinationCreate) =>
  request<StreamDestinationWithKey>(`/api/orgs/${orgId}/stream-destinations`, {
    method: 'POST',
    body: JSON.stringify(body),
  })

/** Altera rótulo, URL ou estado (administrador). Nunca a chave — ver `rotateStreamDestinationKey`. */
export const updateStreamDestination = (orgId: string, id: string, patch: StreamDestinationPatch) =>
  request<StreamDestination>(`/api/orgs/${orgId}/stream-destinations/${id}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
  })

/** Roda a chave (administrador): devolve-a em claro esta única vez. */
export const rotateStreamDestinationKey = (orgId: string, id: string, streamKey: string) =>
  request<StreamDestinationWithKey>(`/api/orgs/${orgId}/stream-destinations/${id}/rotate-key`, {
    method: 'POST',
    body: JSON.stringify({ stream_key: streamKey }),
  })

/**
 * Apaga (administrador). O servidor responde `204` sem corpo, que o `request`
 * (que lê sempre JSON) não sabe tratar — por isso este pedido tem o seu
 * próprio caminho, com a mesma renovação de sessão no `401`.
 */
export async function deleteStreamDestination(orgId: string, id: string): Promise<void> {
  const path = `/api/orgs/${orgId}/stream-destinations/${id}`
  const tentar = () =>
    fetch(path, { method: 'DELETE', headers: authHeader(), credentials: 'same-origin' })
  let res = await tentar()
  if (res.status === 401 && localStorage.getItem('dx_user')) {
    await refreshSession()
    res = await tentar()
  }
  if (!res.ok) {
    const body = await res.json().catch(() => ({ error: res.statusText }))
    throw new ApiError(res.status, body, body?.error ?? res.statusText ?? 'request failed')
  }
}

// ---------- Páginas de emissão: o link próprio de um directo ----------

export type LivePageVisibility = 'link' | 'organization'
export type LivePageState = 'waiting' | 'live' | 'ended'

export interface LivePage {
  id: string
  org_id: string
  slug: string
  title: string
  visibility: LivePageVisibility
  state: LivePageState
  created_by: string
  created_at: string
  started_at?: string | null
  ended_at?: string | null
}

/** O que um espectador recebe — sem dizer quem criou nem de que organização. */
export interface WatchLivePage {
  title: string
  state: LivePageState
  started_at?: string
  /** A playlist HLS, só com a emissão no ar. Muda a cada emissão. */
  playlist_url?: string
}

/** As páginas de quem pede. `403` = sem a capacidade de emitir. */
export const listMyLivePages = (orgId: string, signal?: AbortSignal) =>
  request<{ items: LivePage[]; next_page_token?: string }>(`/api/orgs/${orgId}/live-pages?mine=true`, { signal })

export const createLivePage = (orgId: string, title: string) =>
  request<LivePage>(`/api/orgs/${orgId}/live-pages`, { method: 'POST', body: JSON.stringify({ title }) })

export const updateLivePage = (orgId: string, id: string, patch: Partial<Pick<LivePage, 'title' | 'visibility'>>) =>
  request<LivePage>(`/api/orgs/${orgId}/live-pages/${id}`, { method: 'PATCH', body: JSON.stringify(patch) })

/** `409 live.page.on_air` com a emissão a decorrer. */
export const deleteLivePage = (orgId: string, id: string) =>
  requestEmpty(`/api/orgs/${orgId}/live-pages/${id}`, { method: 'DELETE' })

/** Pública. `401` numa página só para membros; `404` se não existe para quem pede. */
export const watchLivePage = (slug: string, signal?: AbortSignal) =>
  request<WatchLivePage>(`/api/live/${encodeURIComponent(slug)}`, { signal })

// ---------- frontend/l1-consola ----------

/** `GET /api/status` — público, sem sessão (`server/src/main.rs` `status`). */
export interface ServerStatus {
  status: 'ok' | 'degraded' | string
  api: boolean
  db: boolean
  uptime_secs: number
  version: string
}
export async function serverStatus(signal?: AbortSignal): Promise<ServerStatus> {
  const r = await fetch('/api/status', { signal, cache: 'no-store' })
  if (!r.ok) throw new ApiError(r.status, null, r.statusText)
  return (await r.json()) as ServerStatus
}

/**
 * `GET /api/orgs/{org_id}/audit-events/verification` — recalcula a cadeia de hashes do registo
 * de auditoria (migração 0037). Só admins. `intact: false` diz em que registo
 * a cadeia partiu.
 */
export interface AuditChainCheck {
  intact: boolean
  entries: number
  broken_at_seq: number | null
  detail: string
}
export const verifyAudit = (orgId: string, signal?: AbortSignal) =>
  request<AuditChainCheck>(`/api/orgs/${orgId}/audit-events/verification`, { signal })

// Dial-in PSTN — plano de controlo (`server/src/voice.rs`). Salas de voz com
// número e PIN, inventário de DIDs, CDR e resumo de facturação. A camada de
// media (Kamailio + FreeSWITCH, `voice/`) e a ponte FreeSWITCH↔SFU são outra
// coisa: sem a ponte, quem liga fala numa conferência só de voz, não na sala.

export interface VoiceRoomCreated {
  id: string
  room_code: string
  pin: string
  dial_in_number: string | null
  media_backend: string
}
export interface VoiceRoom {
  id: string
  org_id: string
  room_code: string
  pin: string
  did_id: string | null
  media_backend: string
  status: 'active' | 'closed' | string
  created_at: string
}
export interface VoiceParticipant {
  id: string
  channel: string
  caller_number: string
  joined_at: string
  left_at: string | null
}
export interface VoiceDid {
  id: string
  org_id: string | null
  e164: string
  market: string
  model: 'shared' | 'dedicated' | string
  provider: string
  active: boolean
  created_at: string
  /** Ramal a que este número está atribuído (Fase 2 — ver Extension), ou null se livre. */
  extension_id: string | null
}
export interface VoiceCdr {
  id: string
  direction: string
  caller_number: string
  did_e164: string
  duration_secs: number
  cost_estimate: number
  started_at: string
  ended_at: string | null
}
export type VoicePeriod = 'week' | 'month' | 'quarter' | 'year'
export interface VoiceBilling {
  period: string
  calls: number
  total_minutes: number
  total_cost: number
  currency_note: string
}

export const createVoiceRoom = (orgId: string, roomCode: string, didId?: string) =>
  request<VoiceRoomCreated>(`/api/orgs/${orgId}/voice/rooms`, {
    method: 'POST',
    body: JSON.stringify({ room_code: roomCode, ...(didId ? { did_id: didId } : {}) }),
  })
export const getVoiceRoom = (orgId: string, id: string) => request<VoiceRoom>(`/api/orgs/${orgId}/voice/rooms/${id}`)
export const voiceRoomParticipants = (orgId: string, id: string) =>
  request<VoiceParticipant[]>(`/api/orgs/${orgId}/voice/rooms/${id}/participants`)
export const closeVoiceRoom = (orgId: string, id: string) =>
  request<{ ok: boolean }>(`/api/orgs/${orgId}/voice/rooms/${id}/close`, { method: 'POST' })
export const listVoiceDids = (orgId: string, signal?: AbortSignal) =>
  request<VoiceDid[]>(`/api/orgs/${orgId}/voice/dids`, { signal })
export const createVoiceDid = (
  orgId: string,
  did: { e164: string; market?: string; model?: 'shared' | 'dedicated'; provider?: string; org_scoped?: boolean },
) => request<VoiceDid>(`/api/orgs/${orgId}/voice/dids`, { method: 'POST', body: JSON.stringify(did) })
export const listVoiceCdr = (orgId: string, signal?: AbortSignal) =>
  request<VoiceCdr[]>(`/api/orgs/${orgId}/voice/call-records`, { signal })
export const voiceBilling = (orgId: string, period: VoicePeriod = 'month', signal?: AbortSignal) =>
  request<VoiceBilling>(`/api/orgs/${orgId}/voice/billing?period=${period}`, { signal })

// ---------- Ramais internos (extensão SIP) ----------
// Chamada ramal-a-ramal; com um DID atribuído, alcançável do PSTN; e entrada
// numa reunião pelo número de acesso (R273). Ver server/src/ramais.rs para a
// fronteira exacta e para o que NÃO está provado com uma chamada real.

/** Endereço público do servidor SIP dos ramais (configuração da instalação). */
export interface SipServer {
  host: string
  port: number
  transport: 'udp' | 'tcp' | 'tls'
  /** O proxy pronto a colar no softphone: `sip:host:porta;transport=x`. */
  uri: string
}

/** Estado do PIN de um ramal. O VALOR nunca sai numa leitura. */
export type ExtensionPinState = 'unset' | 'set' | 'locked'

export interface Extension {
  id: string
  org_id: string
  /** `null` num ramal da EMPRESA (recepção, sala, portaria): identifica-se pela etiqueta. */
  member_id: string | null
  member_username: string | null
  member_email: string | null
  extension: string
  sip_username: string
  label: string
  active: boolean
  created_at: string
  pin_state: ExtensionPinState
  /** Número curto que um ramal marca para entrar numa reunião (o mesmo para todos). */
  meeting_access_number: string
  /** `null` quando a instalação não configurou o endereço público — nunca se inventa. */
  sip_server: SipServer | null
}
/** Resposta de criação/regeneração: só existe UMA VEZ — copiar para o softphone. */
export interface ExtensionCreated extends Extension {
  sip_password: string
  sip_domain: string
}

export const listExtensions = (orgId: string, signal?: AbortSignal) =>
  request<Extension[]>(`/api/orgs/${orgId}/extensions`, { signal })
export const createExtension = (
  orgId: string,
  /** Sem `member_id` é um ramal da empresa, e a etiqueta é obrigatória. */
  body: { member_id?: string; extension: string; label?: string },
) => request<ExtensionCreated>(`/api/orgs/${orgId}/extensions`, { method: 'POST', body: JSON.stringify(body) })
export const updateExtension = (orgId: string, id: string, body: { label?: string; active?: boolean }) =>
  request<Extension>(`/api/orgs/${orgId}/extensions/${id}`, { method: 'PATCH', body: JSON.stringify(body) })
export const regenerateExtensionPassword = (orgId: string, id: string) =>
  request<ExtensionCreated>(`/api/orgs/${orgId}/extensions/${id}/regenerate-password`, { method: 'POST' })
export const deleteExtension = (orgId: string, id: string) =>
  requestEmpty(`/api/orgs/${orgId}/extensions/${id}`, { method: 'DELETE' })

// ---------- Numeração automática e PIN do ramal (R276) ----------
// O número do ramal, a password SIP e o PIN são três coisas separadas. O PIN
// (6 dígitos) só existe em claro na resposta que o gera. O de um ramal de
// PESSOA é dela — gera-o ou escolhe-o em «o meu ramal»; o administrador só o
// limpa. O de um ramal da EMPRESA é do administrador.

export interface ExtensionRange {
  range_start: number
  range_end: number
  /** Quem entra na organização recebe um ramal do intervalo sozinho (R278). */
  auto_assign_on_join: boolean
}
export const getExtensionRange = (orgId: string, signal?: AbortSignal) =>
  request<ExtensionRange>(`/api/orgs/${orgId}/extension-range`, { signal })
export const putExtensionRange = (orgId: string, body: { range_start: number; range_end: number; /** Ausente = manter o que está gravado. */ auto_assign_on_join?: boolean }) =>
  request<ExtensionRange>(`/api/orgs/${orgId}/extension-range`, { method: 'PUT', body: JSON.stringify(body) })

export interface AssignMissingResult {
  assigned: { id: string; member_id: string; member_username: string; extension: string }[]
  already_assigned: number
  /** Pessoas activas que continuam sem ramal depois desta chamada. */
  remaining: number
  range_exhausted: boolean
  range_start: number
  range_end: number
}
/** Um lote (no máximo 100 ramais). Idempotente: repete-se enquanto `remaining` > 0. */
export const assignMissingExtensions = (orgId: string) =>
  request<AssignMissingResult>(`/api/orgs/${orgId}/extensions/assign-missing`, { method: 'POST' })

/** Um PIN acabado de gerar: só existe UMA VEZ. */
export interface GeneratedPin {
  pin: string
  extension: string
}
export const regenerateExtensionPin = (orgId: string, id: string) =>
  request<GeneratedPin>(`/api/orgs/${orgId}/extensions/${id}/regenerate-pin`, { method: 'POST' })
export const setExtensionPin = (orgId: string, id: string, pin: string) =>
  requestEmpty(`/api/orgs/${orgId}/extensions/${id}/pin`, { method: 'PUT', body: JSON.stringify({ pin }) })
export const clearExtensionPin = (orgId: string, id: string) =>
  requestEmpty(`/api/orgs/${orgId}/extensions/${id}/pin`, { method: 'DELETE' })

/** O ramal de quem está na sessão, numa organização. */
export interface MyExtension {
  id: string
  extension: string
  label: string
  active: boolean
  pin_state: ExtensionPinState
  meeting_access_number: string
}
/** `null` quando a pessoa ainda não tem ramal nesta organização (404). */
export const getMyExtension = async (orgId: string, signal?: AbortSignal): Promise<MyExtension | null> => {
  try {
    return await request<MyExtension>(`/api/orgs/${orgId}/my-extension`, { signal })
  } catch (e) {
    if (e instanceof ApiError && e.status === 404) return null
    throw e
  }
}
export const setMyExtensionPin = (orgId: string, pin: string) =>
  requestEmpty(`/api/orgs/${orgId}/my-extension/pin`, { method: 'PUT', body: JSON.stringify({ pin }) })
export const regenerateMyExtensionPin = (orgId: string) =>
  request<GeneratedPin>(`/api/orgs/${orgId}/my-extension/regenerate-pin`, { method: 'POST' })

// ---------- QR de provisionamento do Linphone (R278) ----------
// O URL leva um bilhete de uso único (10 min). Quando o Linphone o lê, o
// servidor troca a password SIP do ramal e devolve-lhe a configuração: o
// aparelho que estava registado com a anterior deixa de registar.
export interface ProvisioningTicket {
  provisioning_url: string
  expires_at: string
  extension: string
}
export const issueMyProvisioningTicket = (orgId: string) =>
  request<ProvisioningTicket>(`/api/orgs/${orgId}/my-extension/provisioning-ticket`, { method: 'POST' })
export const issueExtensionProvisioningTicket = (orgId: string, id: string) =>
  request<ProvisioningTicket>(`/api/orgs/${orgId}/extensions/${id}/provisioning-ticket`, { method: 'POST' })

// ---------- Fase 2: ramal alcançável do PSTN via DID dedicado ----------
// Só voz directa (bridge ao ramal, sem PIN) — continua SEM ponte para salas
// de reunião em vídeo. Ver server/src/ramais.rs para a fronteira exacta.

export interface ExtensionDidInfo {
  did_id: string
  e164: string
}

export const assignExtensionDid = (orgId: string, id: string, didId: string) =>
  request<ExtensionDidInfo>(`/api/orgs/${orgId}/extensions/${id}/did`, {
    method: 'PUT',
    body: JSON.stringify({ did_id: didId }),
  })
export const unassignExtensionDid = (orgId: string, id: string) =>
  requestEmpty(`/api/orgs/${orgId}/extensions/${id}/did`, { method: 'DELETE' })

/** Tecto de upload de uma gravação no servidor (recordings.rs MAX_RECORDING_BYTES). */
export const MAX_RECORDING_UPLOAD_BYTES = 512 * 1024 * 1024

// ---------- delonix-meet-backend/sms-contactos ----------
// SMS a contactos e de reunião (ADR-0005 §Contactos). Só o cliente de API: os
// ecrãs são da UI nova (`frontend/ui-template-rebuild`). O número de um
// contacto NUNCA sai daqui — manda-se o `user_id` e o servidor resolve-o.

export type SmsPurpose = 'direct' | 'contact' | 'meeting_invite' | 'meeting_reminder'
export type SmsStatus = 'queued' | 'claimed' | 'sent' | 'failed'

export interface SmsMessage {
  id: string
  /** E.164 para admin; mascarado (`+244*******00`) para um membro. */
  to: string
  body: string
  encoding: 'gsm7' | 'ucs2'
  segments: number
  route: 'usb' | 'operator'
  operator: string | null
  device_id: string | null
  status: SmsStatus
  error: string | null
  provider_ref: string | null
  created_at: string
  sent_at: string | null
  purpose: SmsPurpose
  recipient_user_id: string | null
  meeting_id: string | null
  created_by: string | null
}

/** Campos que `GET /api/orgs/{org_id}/employees` acrescenta a cada `Employee`. */
export interface EmployeeSmsFields {
  /** Só para admin ou o próprio; `null` para colegas. */
  phone: string | null
  phone_source: 'odoo' | 'manual' | null
  /** Tem número e não desligou SMS de contactos. */
  can_sms: boolean
}

export type SmsSendPolicy = 'admins' | 'members'

/** Códigos estáveis no início de `error` (ver `smsErrorCode`). */
export type SmsErrorCode =
  | 'sms.recipient_opted_out'
  | 'sms.recipient_no_phone'
  | 'sms.target_ambiguous'
  | 'sms.target_missing'
  | 'sms.idempotency_key_in_use'
  | 'sms.reminder_recurring_unsupported'
  | 'sms.no_org'

/** Extrai o código `sms.*` do texto de erro do servidor, se houver. */
export function smsErrorCode(message: string): SmsErrorCode | null {
  const m = /^(sms\.[a-z_]+)(?::|$)/.exec(message.trim())
  return (m?.[1] as SmsErrorCode | undefined) ?? null
}

/** Envia a um contacto da org. `idempotencyKey`: uma por intenção de envio (repetir não duplica). */
export const sendSmsToContact = (
  orgId: string,
  body: { user_id: string; body: string; route?: 'auto' | 'usb' | 'operator' },
  idempotencyKey?: string,
) =>
  request<SmsMessage>(`/api/orgs/${orgId}/sms/messages`, {
    method: 'POST',
    body: JSON.stringify(body),
    headers: idempotencyKey ? { 'Idempotency-Key': idempotencyKey } : {},
  })

/**
 * Envio AVULSO, a um número escrito à mão — o modo `{to, body}` do mesmo
 * `POST …/sms/messages`, que o servidor só aceita a um admin da organização.
 * `idempotencyKey`: uma por intenção de envio, como no envio a contacto.
 */
export const sendSmsToNumber = (
  orgId: string,
  body: { to: string; body: string; route?: 'auto' | 'usb' | 'operator' },
  idempotencyKey?: string,
) =>
  request<SmsMessage>(`/api/orgs/${orgId}/sms/messages`, {
    method: 'POST',
    body: JSON.stringify(body),
    headers: idempotencyKey ? { 'Idempotency-Key': idempotencyKey } : {},
  })

/** Admin vê todas as mensagens da org; membro vê só as que enviou. */
export const listSmsMessages = (orgId: string, pageSize = 50, signal?: AbortSignal) =>
  request<{ items: SmsMessage[]; next_page_token: string | null }>(
    `/api/orgs/${orgId}/sms/messages?page_size=${pageSize}`,
    { signal },
  )

export const getSmsMessage = (orgId: string, messageId: string) =>
  request<SmsMessage>(`/api/orgs/${orgId}/sms/messages/${messageId}`)

export const getSmsPolicy = (orgId: string) =>
  request<{ send_policy: SmsSendPolicy }>(`/api/orgs/${orgId}/sms/policy`)

export const setSmsPolicy = (orgId: string, sendPolicy: SmsSendPolicy) =>
  request<{ send_policy: SmsSendPolicy }>(`/api/orgs/${orgId}/sms/policy`, {
    method: 'PUT',
    body: JSON.stringify({ send_policy: sendPolicy }),
  })

// ---------- SMS: gateways USB/telefone, dispositivos e encaminhamento ----------

export interface SmsGateway {
  id: string
  name: string
  prefix: string
  created_at: string
  last_seen_at: string | null
  online: boolean
}
/** Devolvido só na criação — o token completo (`dlxg_...`) não volta a aparecer. */
export interface CreatedSmsGateway {
  id: string
  name: string
  prefix: string
  token: string
}
export interface SmsDevice {
  id: string
  gateway_id: string
  gateway_name: string
  device_key: string
  vendor_id: string
  product_id: string
  manufacturer: string | null
  product: string | null
  serial: string | null
  kind: string
  transport: string
  port: string | null
  capable: boolean
  reason: string | null
  operator_name: string | null
  signal_percent: number | null
  last_seen_at: string
  online: boolean
  selected: boolean
}
export interface SmsOperatorInfo {
  operator: string
  label: string
  prefixes: string[]
  configured: boolean
}
export interface SmsRoute {
  device_id: string | null
  operators: SmsOperatorInfo[]
}

export const listSmsGateways = (orgId: string, signal?: AbortSignal) =>
  request<SmsGateway[]>(`/api/orgs/${orgId}/sms/gateways`, { signal })

export const createSmsGateway = (orgId: string, name?: string) =>
  request<CreatedSmsGateway>(`/api/orgs/${orgId}/sms/gateways`, {
    method: 'POST',
    body: JSON.stringify({ name: name ?? '' }),
  })

export const revokeSmsGateway = (orgId: string, gatewayId: string) =>
  requestEmpty(`/api/orgs/${orgId}/sms/gateways/${gatewayId}`, { method: 'DELETE' })

export const listSmsDevices = (orgId: string, signal?: AbortSignal) =>
  request<SmsDevice[]>(`/api/orgs/${orgId}/sms/devices`, { signal })

export const getSmsRoute = (orgId: string, signal?: AbortSignal) =>
  request<SmsRoute>(`/api/orgs/${orgId}/sms/route`, { signal })

export const putSmsRoute = (orgId: string, deviceId: string | null) =>
  request<SmsRoute>(`/api/orgs/${orgId}/sms/route`, {
    method: 'PUT',
    body: JSON.stringify({ device_id: deviceId }),
  })

/** O próprio ou um admin. `phone: null` apaga (fica `manual`); `follow_directory` devolve o campo ao Odoo. */
export const setMemberPhone = (
  orgId: string,
  userId: string,
  change: { phone: string | null } | { follow_directory: true },
) =>
  request<{ user_id: string; phone: string | null; phone_source: 'manual' | null }>(
    `/api/orgs/${orgId}/members/${userId}/phone`,
    { method: 'PUT', body: JSON.stringify(change) },
  )

export interface SmsPreferences {
  contact_opt_out: boolean
  meeting_opt_out: boolean
  phones: { org_id: string; org_name: string; phone: string | null; phone_source: 'odoo' | 'manual' | null }[]
}

export const getSmsPreferences = () => request<SmsPreferences>('/api/users/me/sms-preferences')

export const setSmsPreferences = (prefs: { contact_opt_out?: boolean; meeting_opt_out?: boolean }) =>
  request<SmsPreferences>('/api/users/me/sms-preferences', { method: 'PUT', body: JSON.stringify(prefs) })

export interface MeetingSmsOptions {
  sms_invite?: boolean
  /** 5–1440; recusado (422) com recorrência. */
  sms_reminder_min?: number | null
}

export interface MeetingSmsReport {
  invite: { queued: number; skipped: { user_id: string; reason: string }[] } | null
  reminder_min: number | null
}

/** `createMeeting` com as opções de SMS; `sms` só vem quando foram pedidas. */
export const createMeetingWithSms = (m: Parameters<typeof createMeeting>[0] & MeetingSmsOptions) =>
  request<Meeting & { conflicts: Conflicts; sms?: MeetingSmsReport }>('/api/meetings', {
    method: 'POST',
    body: JSON.stringify(m),
  })

// ---------------------------------------------------------------------------
//  Pesquisa — contrato `docs/reference/pesquisa.md` (ADR-0007) do backend.
//  Ctrl+K (`/api/search`), descrição das listas (`/api/search/schemas`), as
//  listas estilo Odoo (parâmetros uniformes na própria colecção) e os
//  favoritos (`/api/users/me/saved-searches`).
// ---------------------------------------------------------------------------

/** Código estável do envelope de erro plano (ADR-0006 §3): `search.invalid_filter`… */
export function apiErrorCode(e: unknown): string | null {
  if (!(e instanceof ApiError)) return null
  const b = e.body as { code?: unknown } | null
  return b && typeof b === 'object' && typeof b.code === 'string' ? b.code : null
}

export type SearchType =
  | 'meetings'
  | 'recordings'
  | 'people'
  | 'whiteboards'
  | 'rooms'
  | 'messages'
  | 'stream_destinations'
  | 'webhooks'
  | 'audit_events'

/** Ordem fixa dos grupos (a da tabela do contrato). */
export const SEARCH_TYPES: SearchType[] = [
  'meetings',
  'recordings',
  'people',
  'whiteboards',
  'rooms',
  'messages',
  'stream_destinations',
  'webhooks',
  'audit_events',
]

/** Texto partido em segmentos; a UI escapa cada um e realça os `match`. Nunca HTML. */
export interface HighlightSegment {
  text: string
  match: boolean
}

export interface SearchHit {
  type: SearchType
  id: string
  title: string
  subtitle: string | null
  highlight: HighlightSegment[]
  matched_in: string
  score: number
  /** Ids para abrir: `{recording_id, at_secs}`, `{room_code, message_id, created_at}`… */
  target: Record<string, string | number | null>
  href: string
  occurred_at: string | null
}

export interface SearchResultGroup {
  type: SearchType
  count: number
  count_kind: 'exact' | 'at_least'
  more_href: string
  items: SearchHit[]
}

export interface GlobalSearchResult {
  query: string
  took_ms: number
  groups: SearchResultGroup[]
  skipped: { type: SearchType; code: string }[]
}

export const globalSearch = (q: string, opts: { types?: SearchType[]; limit?: number } = {}, signal?: AbortSignal) => {
  const p = new URLSearchParams({ q })
  if (opts.types?.length) p.set('types', opts.types.join(','))
  if (opts.limit) p.set('limit', String(opts.limit))
  return request<GlobalSearchResult>(`/api/search?${p}`, { signal })
}

export type SearchFieldType = 'text' | 'enum' | 'number' | 'datetime' | 'bool' | 'user' | 'ref'
export type SearchOperator =
  | 'eq'
  | 'ne'
  | 'contains'
  | 'not_contains'
  | 'starts_with'
  | 'in'
  | 'not_in'
  | 'is_set'
  | 'is_not_set'
  | 'lt'
  | 'lte'
  | 'gt'
  | 'gte'
  | 'between'
  | 'in_period'
export type DateGranularity = 'day' | 'week' | 'month' | 'quarter' | 'year'

export interface SearchSchemaField {
  name: string
  label: string
  type: SearchFieldType
  operators: SearchOperator[]
  filterable: boolean
  sortable: boolean
  groupable: boolean
  granularities?: DateGranularity[]
  /** `['sum']`, `['sum','avg']`… sobre o conjunto filtrado do grupo. */
  aggregates: string[]
  options?: { value: string; label: string }[]
}

/** Nó do domínio: `[campo, op]`, `[campo, op, valor]`, `{and}`, `{or}`, `{not}`. Lista no topo = E. */
export type DomainNode =
  | [string, SearchOperator]
  | [string, SearchOperator, unknown]
  | { and: DomainNode[] }
  | { or: DomainNode[] }
  | { not: DomainNode }
export type Domain = DomainNode | DomainNode[]

export interface SearchSchema {
  resource: string
  label: string
  /** `/api/recordings`, ou com `{org_id}` quando `org_scoped`. */
  collection: string
  org_scoped: boolean
  timezone: string
  text_search: { fields: string[]; typo_tolerant: boolean }
  fields: SearchSchemaField[]
  filters: { name: string; label: string; group: string; filter: Domain }[]
  group_by: { value: string; label: string }[]
  default_order: string[]
  periods: string[]
}

export const searchSchema = (resource: string, signal?: AbortSignal) =>
  request<SearchSchema>(`/api/search/schemas/${encodeURIComponent(resource)}`, { signal })

export interface ListQuery {
  q?: string
  filter?: Domain | null
  filters?: string[]
  group_by?: string[]
  order_by?: string[]
  page_size?: number
  page_token?: string | null
  groups_page_token?: string | null
}

export interface ListGroup {
  key: string | null
  label: string | null
  count: number
  aggregates: Record<string, Record<string, number>>
  range?: { from: string; to: string }
  /** O nó a JUNTAR ao `filter` corrente para abrir o grupo. */
  filter: Domain
  /** O que falta agrupar dentro deste grupo. */
  group_by: string[]
}

export interface ListEnvelope<T> {
  items: (T & { search?: { score: number; highlight: HighlightSegment[] } })[]
  next_page_token: string | null
  total: number
  total_kind: 'exact' | 'at_least'
  groups?: ListGroup[]
  next_groups_page_token?: string | null
}

/** Caminho da colecção a partir do schema — nunca escrito à mão por ecrã. */
export function collectionPath(schema: Pick<SearchSchema, 'collection' | 'org_scoped'>, orgId?: string | null): string {
  if (!schema.collection.startsWith('/api/')) throw new Error('collection fora de /api')
  if (!schema.org_scoped) return schema.collection
  if (!orgId) throw new Error('org_id em falta')
  return schema.collection.replace('{org_id}', encodeURIComponent(orgId))
}

/** Parâmetros da lista. Leva SEMPRE `page_size`: assim a resposta é o envelope, nunca o array herdado. */
export function listQueryString(query: ListQuery): string {
  const p = new URLSearchParams()
  if (query.q?.trim()) p.set('q', query.q.trim())
  const f = query.filter
  if (f && !(Array.isArray(f) && f.length === 0)) p.set('filter', JSON.stringify(f))
  if (query.filters?.length) p.set('filters', query.filters.join(','))
  if (query.group_by?.length) p.set('group_by', query.group_by.join(','))
  if (query.order_by?.length) p.set('order_by', query.order_by.join(','))
  p.set('page_size', String(query.page_size ?? 50))
  if (query.page_token) p.set('page_token', query.page_token)
  if (query.groups_page_token) p.set('groups_page_token', query.groups_page_token)
  return p.toString()
}

/**
 * `extra`: parâmetros próprios da colecção que não são da pesquisa (o `scope`
 * da biblioteca de gravações). Vão em TODOS os pedidos da lista — página,
 * grupos e abrir um grupo —, porque escolhem a colecção e não o filtro.
 */
export const searchList = <T>(path: string, query: ListQuery, signal?: AbortSignal, extra?: Record<string, string>) => {
  const p = new URLSearchParams(listQueryString(query))
  for (const [k, v] of Object.entries(extra ?? {})) p.set(k, v)
  return request<ListEnvelope<T>>(`${path}?${p.toString()}`, { signal })
}

export interface SavedSearchQuery {
  q?: string
  filter?: Domain | null
  filters?: string[]
  group_by?: string[]
  order_by?: string[]
}

export interface SavedSearch {
  id: string
  resource: string
  name: string
  query: SavedSearchQuery
  shared: boolean
  is_default: boolean
  owner: { id: string; username: string }
  editable: boolean
  valid: boolean
  invalid_code: string | null
  created_at: string
  updated_at: string
}

export const listSavedSearches = (resource: string, signal?: AbortSignal) =>
  request<Page<SavedSearch>>(`/api/users/me/saved-searches?resource=${encodeURIComponent(resource)}&page_size=100`, { signal })

export const createSavedSearch = (body: { resource: string; name: string; query: SavedSearchQuery; shared: boolean; is_default: boolean }) =>
  request<SavedSearch>('/api/users/me/saved-searches', { method: 'POST', body: JSON.stringify(body) })

export const updateSavedSearch = (
  id: string,
  body: Partial<{ name: string; query: SavedSearchQuery; shared: boolean; is_default: boolean }>,
) => request<SavedSearch>(`/api/users/me/saved-searches/${encodeURIComponent(id)}`, { method: 'PATCH', body: JSON.stringify(body) })

export const deleteSavedSearch = (id: string) =>
  request<void>(`/api/users/me/saved-searches/${encodeURIComponent(id)}`, { method: 'DELETE' })

// ---------- delonix-meet-backend/convidado-sem-conta ----------
//
// Convidado SEM conta. Estas funções são o contrato do ecrã de entrada de
// convidado (`pages/PortaDeConvidado.tsx`); quem as chama é `convidado.ts`, que
// guarda o bilhete e o entrega à sala.
//
// Fluxo: `guestJoin(código, nome)` → `room_token` + `ice_servers` → abrir
// `/ws?token=…` → chega `waiting` → o anfitrião admite → chega `joined`. A partir
// daí a sala é igual à de um membro. O convidado NÃO tem sessão: não chama
// `joinRoom`, `iceServers`, `roomChatHistory`, `listRecordings`, `postQos`,
// `postTimings` nem nenhuma outra rota autenticada (todas dão 401). Na sala de
// espera e na lista, o anfitrião recebe-o com `is_guest: true` no `PeerInfo`.

/** O que um convidado vê da sala — sem dono nem política. */
export interface GuestRoomView {
  code: string
  name: string
  topology: string
  e2ee: boolean
  format: string
}

export interface GuestJoinOk {
  room: GuestRoomView
  /** Token de sala (`typ: room`, `origin: guest`, `guest: true`) — só serve para o `/ws`. */
  room_token: string
  ws_path: string
  /** Validade do token em segundos. Uma reentrada pede um novo `guestJoin`. */
  expires_in: number
  guest: { id: string; display_name: string }
  /** Mesma forma do `/api/ice-servers` (que o convidado não pode chamar). */
  ice_servers: RTCConfiguration
}

/**
 * Porque é que a entrada falhou, em termos do ecrã:
 * - `closed`: a sala não aceita convidados sem conta (403) → «inicia sessão»;
 * - `not_found`: o código não existe (404);
 * - `invalid_name`: nome vazio, > 60 caracteres ou com caracteres invisíveis (400);
 * - `rate_limited`: demasiadas tentativas (429) → esperar `retryAfterSecs` (o que falta da janela);
 * - `unavailable`: outra coisa (rede, 5xx).
 */
export type GuestJoinFailure = 'closed' | 'not_found' | 'invalid_name' | 'rate_limited' | 'unavailable'

export class GuestJoinError extends ApiError {
  constructor(
    status: number,
    body: unknown,
    readonly reason: GuestJoinFailure,
    readonly retryAfterSecs: number | null,
  ) {
    super(status, body, reason)
    this.name = 'GuestJoinError'
  }
}

export function guestJoinFailure(status: number): GuestJoinFailure {
  if (status === 403) return 'closed'
  if (status === 404) return 'not_found'
  if (status === 400 || status === 422) return 'invalid_name'
  if (status === 429) return 'rate_limited'
  return 'unavailable'
}

/** Máximo de caracteres do nome — o servidor recusa acima disto. */
export const GUEST_NAME_MAX = 60

/**
 * `POST /api/rooms/{code}/guest-join`. Pedido PÚBLICO: vai sem `Authorization`
 * mesmo que haja sessão neste browser (um membro entra por `joinRoom`), e um 401
 * aqui nunca dispara renovação de sessão.
 */
export async function guestJoin(code: string, displayName: string): Promise<GuestJoinOk> {
  let res: Response
  try {
    res = await fetch(`/api/rooms/${encodeURIComponent(code)}/guest-join`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      credentials: 'omit',
      body: JSON.stringify({ display_name: displayName }),
    })
  } catch {
    throw new GuestJoinError(0, null, 'unavailable', null)
  }
  if (!res.ok) {
    const body = await res.json().catch(() => null)
    const ra = Number(res.headers.get('retry-after'))
    throw new GuestJoinError(res.status, body, guestJoinFailure(res.status), Number.isFinite(ra) && ra > 0 ? ra : null)
  }
  return res.json()
}

export interface RoomEntrance {
  code: string
  name: string
  allow_guests: boolean
  waiting_room: boolean
  e2ee: boolean
  /** Hora marcada, quando a sala é de uma reunião agendada. */
  starts_at: string | null
  duration_min: number | null
  /** `true` quando já se pode entrar: sala ad-hoc, anfitrião arrancou, ou a hora chegou. */
  open: boolean
}

/**
 * `GET /api/rooms/{code}/entrance`. PÚBLICO, como o `guest-join`: é o que o
 * ecrã de entrada precisa de saber ANTES de haver sessão nenhuma — quem abre
 * um link partilhado pode não ter conta. Vai sem `Authorization` de propósito
 * (a resposta é a mesma com ou sem ela) e um erro aqui nunca dispara renovação
 * de sessão.
 */
export async function roomEntrance(code: string, signal?: AbortSignal): Promise<RoomEntrance> {
  const res = await fetch(`/api/rooms/${encodeURIComponent(code)}/entrance`, { credentials: 'omit', signal })
  if (!res.ok) throw new ApiError(res.status, await res.json().catch(() => null), 'room_entrance')
  return res.json()
}

/** `PATCH /api/rooms/{code}` — só o dono. Liga/desliga convidados sem conta. */
export const setRoomAllowGuests = (code: string, allowGuests: boolean) =>
  request<Room & { allow_guests: boolean }>(`/api/rooms/${encodeURIComponent(code)}`, {
    method: 'PATCH',
    body: JSON.stringify({ allow_guests: allowGuests }),
  })

// ============================================================================
//  Telefonia (ADR-0009) — troncos, plano de marcação, SIP, chamadas e consumo.
//  As 23 operações de `/api/orgs/{org_id}/telephony/*`, tal como estão no
//  contrato (docs/reference/openapi/bff.json). Só administradores da org.
//
//  Valores enumerados: os que o servidor fixa estão como união; onde o contrato
//  diz só `string`, a união fica ABERTA (`| (string & {})`) — um valor novo do
//  servidor não pode partir a consola nem ser «corrigido» para um conhecido.
// ============================================================================

type Aberto<T extends string> = T | (string & {})

/** Dinheiro como o servidor o manda: decimal em texto, nunca `number`. */
export interface Money {
  amount: string
  currency: string
}

export type TrunkScope = 'national' | 'international'
export type SipTransport = 'udp' | 'tcp' | 'tls'
export type SrtpMode = 'mandatory' | 'optional' | 'off'
export type TrunkState = 'up' | 'degraded' | 'down' | 'unknown'

export interface TrunkStatus {
  state: Aberto<TrunkState>
  /** Porque é que o estado é este — CÓDIGOS de máquina (`sip_not_configured`…), a traduzir. */
  reasons: string[]
  registration?: string | null
  channels_in_use?: number | null
  channels_max: number
  /** Taxa de chamadas atendidas na janela; `null` sem tentativas (ver `asr_reason`). */
  asr?: number | null
  asr_answered: number
  asr_attempts: number
  asr_reason?: string | null
  asr_window_hours: number
  measured_at: string
}

export interface Trunk {
  id: string
  name: string
  short_code: string
  gateway_name: string
  host: string
  port: number
  transport: Aberto<SipTransport>
  srtp: Aberto<SrtpMode>
  scope: Aberto<TrunkScope>
  role: Aberto<'primary' | 'reserve' | 'international'>
  reserve_rank?: number | null
  position: number
  prefixes: string[]
  max_channels: number
  enabled: boolean
  register: boolean
  username: string
  /** A password NUNCA vem num GET (R214): só se sabe se existe. */
  password_configured: boolean
  current_price_per_min?: Money | null
  status: TrunkStatus
  created_at: string
  updated_at: string
}

export interface CreateTrunkReq {
  name: string
  short_code: string
  host: string
  max_channels: number
  port?: number
  transport?: SipTransport
  srtp?: SrtpMode
  scope?: TrunkScope
  prefixes?: string[]
  enabled?: boolean
  register?: boolean
  username?: string
  password?: string | null
  price_per_min?: Money | null
}

/** PATCH: só vai o que muda. `password: null` não apaga — omite-se para manter. */
export type UpdateTrunkReq = Partial<Omit<CreateTrunkReq, 'price_per_min'>>

export interface TrunkPrice {
  id: string
  trunk_id: string
  price_per_min: Money
  valid_from: string
  /** É este o preço que vale agora? Os anteriores ficam para o custo histórico (R212). */
  in_force: boolean
  created_at: string
}

export interface ExchangeRate {
  id: string
  currency: string
  aoa_per_unit: string
  valid_from: string
  created_at: string
}

export type DialRuleAction = 'external' | 'extension' | 'room_pin' | 'block'

export interface DialRule {
  pattern: string
  description: string
  action: Aberto<DialRuleAction>
  trunk_id?: string | null
  fallback_trunk_id?: string | null
  record?: boolean
  emergency?: boolean
}

export interface DialPlan {
  rules: DialRule[]
  /** Números de emergência: nunca bloqueados, gravados nem travados por limite (R210). */
  emergency_numbers: string[]
  version: number
  updated_at?: string | null
}

export interface TrunkSummary {
  id: string
  name: string
  short_code: string
}

export interface TestNumberResult {
  dialed: string
  e164?: string | null
  outcome: string
  action?: string | null
  emergency: boolean
  recorded: boolean
  matched_rule?: { position: number; pattern: string; description: string } | null
  overridden_rule_position?: number | null
  trunk?: TrunkSummary | null
  fallbacks: TrunkSummary[]
  estimated_price_per_min?: Money | null
  price_reason?: string | null
}

export interface SipSettings {
  configured: boolean
  domain?: string | null
  sbc_host?: string | null
  transport?: string | null
  srtp?: string | null
  username?: string | null
  password_configured: boolean
  codecs: string[]
  updated_at?: string | null
}

export interface PutSipSettingsReq {
  domain: string
  transport: SipTransport
  srtp: SrtpMode
  sbc_host?: string
  username?: string
  password?: string | null
  codecs?: string[]
}

export interface RevealedSipCredentials {
  domain: string
  username: string
  password: string
}

export interface TelephonyComponent {
  software: string
  version?: string | null
  uptime_secs?: number | null
}

export interface SipRegistration {
  state: Aberto<'healthy' | 'degraded' | 'down' | 'not_configured'>
  reasons: string[]
  domain?: string | null
  sbc_host?: string | null
  transport?: string | null
  srtp?: string | null
  sbc?: TelephonyComponent | null
  sbc_error?: string | null
  media?: TelephonyComponent | null
  media_error?: string | null
  channels: { in_use?: number | null; max: number }
  sessions_active?: number | null
  trunks: { total: number; up: number; degraded: number; down: number; unknown: number }
  /** Medições podem faltar: sem chamadas na janela não há jitter (ver `reason`). */
  quality: {
    calls: number
    window_hours: number
    jitter_ms?: number | null
    loss_pct?: number | null
    mos?: number | null
    reason?: string | null
  }
  codecs_configured: string[]
  codecs_offered: string[]
  measured_at: string
}

export interface OutboundCall {
  id: string
  purpose: string
  status: Aberto<'dialing' | 'ringing' | 'answered' | 'failed'>
  to_masked: string
  trunk_ids: string[]
  rule_position?: number | null
  emergency: boolean
  record: boolean
  room_code?: string | null
  answer_latency_ms?: number | null
  answered_at?: string | null
  billsec?: number | null
  hangup_cause?: string | null
  error?: string | null
  created_at: string
  finished_at?: string | null
}

export type CallOutcome = 'answered' | 'busy' | 'no_answer' | 'failed' | 'forwarded' | 'waiting_room' | 'wrong_pin'

export interface CallRecord {
  id: string
  direction: Aberto<'inbound' | 'outbound'>
  from_number: string
  to_number: string
  destination_label?: string | null
  outcome: Aberto<CallOutcome>
  hangup_cause?: string | null
  started_at: string
  answered_at?: string | null
  ended_at: string
  duration_secs: number
  billsec: number
  emergency: boolean
  recorded: boolean
  room_code?: string | null
  trunk_id?: string | null
  trunk_name?: string | null
  /** `null` quando não foi possível custear — o porquê vem em `cost_reason`. */
  cost?: Money | null
  cost_reason?: string | null
}

export interface CallRecordFilter extends PageParams {
  direction?: 'inbound' | 'outbound'
  trunk_id?: string
  outcome?: CallOutcome
}

export interface TelephonyUsage {
  /** `YYYY-MM`, no fuso que o servidor diz em `timezone`. */
  month: string
  timezone: string
  calls: number
  minutes: number
  unpriced_calls: number
  totals: Money[]
  total_aoa?: Money | null
  total_aoa_reason?: string | null
  by_trunk: {
    trunk_id?: string | null
    trunk_name?: string | null
    calls: number
    minutes: number
    cost: Money[]
    cost_aoa?: Money | null
    share_pct?: number | null
  }[]
}

const tel = (orgId: string, resto = '') => `/api/orgs/${orgId}/telephony${resto}`

function query(params: Record<string, string | number | null | undefined>): string {
  const q = new URLSearchParams()
  for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== null && v !== '') q.set(k, String(v))
  const s = q.toString()
  return s ? `?${s}` : ''
}

/**
 * O código de erro `telephony.*` de uma falha da API, ou `null`. É por ele
 * que a interface escolhe a mensagem — nunca pelo texto, que é do servidor.
 */
export function telephonyErrorCode(err: unknown): string | null {
  if (!(err instanceof ApiError)) return null
  const code = (err.body as { code?: unknown } | null)?.code
  return typeof code === 'string' && code.startsWith('telephony.') ? code : null
}

// ---- troncos ----
export const listTrunks = (orgId: string, p?: PageParams & { asr_window_hours?: number }, signal?: AbortSignal) =>
  request<Page<Trunk>>(tel(orgId, `/trunks${query({ ...p })}`), { signal })
export const getTrunk = (orgId: string, trunkId: string, signal?: AbortSignal) =>
  request<Trunk>(tel(orgId, `/trunks/${trunkId}`), { signal })
export const createTrunk = (orgId: string, body: CreateTrunkReq) =>
  request<Trunk>(tel(orgId, '/trunks'), { method: 'POST', body: JSON.stringify(body) })
export const updateTrunk = (orgId: string, trunkId: string, body: UpdateTrunkReq) =>
  request<Trunk>(tel(orgId, `/trunks/${trunkId}`), { method: 'PATCH', body: JSON.stringify(body) })
/** 204 sem corpo. Um tronco usado por uma regra do plano recusa-se (`telephony.trunk_in_use`). */
export const deleteTrunk = (orgId: string, trunkId: string) =>
  requestEmpty(tel(orgId, `/trunks/${trunkId}`), { method: 'DELETE' })
/** A ordem É o encaminhamento: manda-se a lista inteira, na ordem pretendida. */
export const setTrunkOrder = (orgId: string, trunkIds: string[]) =>
  request<Page<Trunk>>(tel(orgId, '/trunk-order'), { method: 'PUT', body: JSON.stringify({ trunk_ids: trunkIds }) })

// ---- preços e câmbio ----
export const listTrunkPrices = (orgId: string, trunkId: string, p?: PageParams, signal?: AbortSignal) =>
  request<Page<TrunkPrice>>(tel(orgId, `/trunks/${trunkId}/prices${pageQuery(p)}`), { signal })
export const createTrunkPrice = (orgId: string, trunkId: string, body: { price_per_min: Money; valid_from?: string }) =>
  request<TrunkPrice>(tel(orgId, `/trunks/${trunkId}/prices`), { method: 'POST', body: JSON.stringify(body) })
export const listExchangeRates = (orgId: string, p?: PageParams, signal?: AbortSignal) =>
  request<Page<ExchangeRate>>(tel(orgId, `/exchange-rates${pageQuery(p)}`), { signal })
export const createExchangeRate = (
  orgId: string,
  body: { currency: string; aoa_per_unit: string; valid_from?: string },
) => request<ExchangeRate>(tel(orgId, '/exchange-rates'), { method: 'POST', body: JSON.stringify(body) })

// ---- plano de marcação ----
export const getDialPlan = (orgId: string, signal?: AbortSignal) =>
  request<DialPlan>(tel(orgId, '/dial-plan'), { signal })
/** Substitui o plano inteiro: a ordem das regras é a ordem em que casam. */
export const putDialPlan = (orgId: string, rules: DialRule[]) =>
  request<DialPlan>(tel(orgId, '/dial-plan'), { method: 'PUT', body: JSON.stringify({ rules }) })
/** Não liga a ninguém: diz que regra casaria, por que tronco sairia e a que preço. */
export const testDialNumber = (orgId: string, number: string) =>
  request<TestNumberResult>(tel(orgId, '/dial-plan/test'), { method: 'POST', body: JSON.stringify({ number }) })

// ---- SIP ----
export const getSipSettings = (orgId: string, signal?: AbortSignal) =>
  request<SipSettings>(tel(orgId, '/sip-settings'), { signal })
export const putSipSettings = (orgId: string, body: PutSipSettingsReq) =>
  request<SipSettings>(tel(orgId, '/sip-settings'), { method: 'PUT', body: JSON.stringify(body) })
/**
 * A ÚNICA saída da password SIP (R214): exige reautenticação (password ou código
 * MFA), bloqueia às cinco falhas (`telephony.reauth_rate_limited`) e fica na
 * auditoria. Quem chama não guarda o resultado — mostra-o e larga-o.
 */
export const revealSipCredentials = (orgId: string, reauth: { password?: string; mfa_code?: string }) =>
  request<RevealedSipCredentials>(tel(orgId, '/sip-settings/reveal-credentials'), {
    method: 'POST',
    body: JSON.stringify(reauth),
  })
export const getSipRegistration = (orgId: string, signal?: AbortSignal) =>
  request<SipRegistration>(tel(orgId, '/sip-registration'), { signal })
/** 202: o registo reinicia em fundo; `gateways` é quantos foram reiniciados. */
export const restartSipRegistration = (orgId: string) =>
  request<{ gateways: number }>(tel(orgId, '/sip-registration/restart'), { method: 'POST' })

// ---- chamadas ----
/** 202: a chamada de teste arranca em fundo — acompanha-se com `getTestCall`. */
export const startTestCall = (orgId: string, number: string) =>
  request<OutboundCall>(tel(orgId, '/test-calls'), { method: 'POST', body: JSON.stringify({ number }) })
export const getTestCall = (orgId: string, testCallId: string, signal?: AbortSignal) =>
  request<OutboundCall>(tel(orgId, `/test-calls/${testCallId}`), { signal })
export const listTestCalls = (orgId: string, p?: PageParams, signal?: AbortSignal) =>
  request<Page<OutboundCall>>(tel(orgId, `/test-calls${pageQuery(p)}`), { signal })
export const listCallRecords = (orgId: string, f?: CallRecordFilter, signal?: AbortSignal) =>
  request<Page<CallRecord>>(tel(orgId, `/call-records${query({ ...f })}`), { signal })
/** `month` em `YYYY-MM`; sem ele, o mês corrente no fuso do servidor. */
export const getTelephonyUsage = (orgId: string, month?: string, signal?: AbortSignal) =>
  request<TelephonyUsage>(tel(orgId, `/usage${query({ month })}`), { signal })

// ---------------------------------------------------------------------------
//  OAuth 2.1 — o consentimento de um agente (ADR-0028)
//
//  O ecrã de consentimento é da web de propósito: o servidor valida e
//  redirecciona, mas quem desenha e quem pergunta é esta aplicação, com
//  sessão. As três funções abaixo são tudo o que ele precisa.
// ---------------------------------------------------------------------------

/** Os parâmetros do fluxo, tal como chegam no endereço. Opacos para nós. */
export interface OAuthRequestParams {
  response_type: string
  client_id: string
  redirect_uri: string
  scope: string
  code_challenge: string
  code_challenge_method: string
  resource: string
  state?: string
}

export interface OAuthScopeInfo {
  scope: string
  /** O que este escopo abre, em linguagem de pessoa. Vem do servidor. */
  describes: string
  read_only: boolean
}

export interface OAuthConsentInfo {
  client_name: string
  /** O cliente registou-se a si mesmo (RFC 7591) — quem consente deve sabê-lo. */
  registered_dynamically: boolean
  organization_id: string
  organization_name: string
  scopes: OAuthScopeInfo[]
  already_granted: boolean
}

export interface OAuthGrant {
  id: string
  client_id: string
  client_name: string
  scopes: string[]
  created_at: string
  updated_at: string
}

export const oauthConsentInfo = (p: OAuthRequestParams, signal?: AbortSignal) =>
  request<OAuthConsentInfo>(`/api/oauth/authorization-info${query({ ...p })}`, { signal })

/** Devolve para onde o browser vai a seguir — com o código, ou com `access_denied`. */
export const oauthDecide = (p: OAuthRequestParams, approve: boolean) =>
  request<{ redirect_to: string }>('/api/oauth/authorizations', {
    method: 'POST',
    body: JSON.stringify({ ...p, approve }),
  })

export const listOauthGrants = () => request<OAuthGrant[]>('/api/users/me/oauth-grants')

/** Retirar o consentimento TERMINA as sessões do agente — morre no mesmo instante. */
export const revokeOauthGrant = (grantId: string) =>
  request<void>(`/api/users/me/oauth-grants/${encodeURIComponent(grantId)}`, { method: 'DELETE' })

// ---------- Estúdio de TV: estúdios, códigos de emparelhamento e fontes ----------
// O servidor serve isto desde o ADR-0014 (`server/src/studio.rs`): o Estúdio
// emite um código `XXXX-XXXX` de vida curta, o telefone resgata-o e recebe a
// SALA e um token de fonte. O cartão «Phone as a camera» dizia «a aguardar
// servidor» porque o web nunca foi ligado — o servidor já cá estava.

export interface Studio {
  id: string
  name: string
  room_code: string
  created_at: string
}

/** O código só aparece NESTA resposta — depois disto a base só tem o hash. */
export interface NewPairingCode {
  id: string
  /** `XXXX-XXXX`, em Crockford base32. */
  code: string
  expires_at: string
  number: number | null
  label: string
  max_attempts: number
  room_code: string
}

export interface PairingCode {
  id: string
  number: number | null
  label: string
  expires_at: string
  attempts: number
  max_attempts: number
  consumed_at: string | null
  /** `active` · `consumed` · `expired` · `burned`. */
  state: 'active' | 'consumed' | 'expired' | 'burned'
  created_at: string
}

/** O que o telefone recebe ao resgatar: onde entrar e com que credencial. */
export interface Pairing {
  source_id: string
  studio_id: string
  number: number
  ws_path: string
  label: string
  room_code: string
  source_token: string
  expires_at: string
  /** STUN/TURN: uma fonte não tem conta para pedir `/api/ice-servers`. */
  ice_servers: RTCConfiguration
}

/** Devolve o ENVELOPE (`{items}`), como as outras listagens — não um array. */
export const listStudios = (orgId: string) =>
  request<{ items: Studio[]; next_page_token?: string }>(`/api/orgs/${orgId}/studios`)

export const createStudio = (orgId: string, name: string) =>
  request<Studio>(`/api/orgs/${orgId}/studios`, { method: 'POST', body: JSON.stringify({ name }) })

/** Uma câmara emparelhada: existe na base mesmo com o telefone desligado. */
export interface StudioSource {
  id: string
  studio_id: string
  number: number
  label: string
  /** `phone_app` — por agora o único. */
  kind: string
  device: { model: string; platform: string; app_version: string }
  paired_at: string
  revoked_at: string | null
  last_seen_at: string | null
  /** `true` enquanto o `/ws` da fonte estiver aberto. */
  connected: boolean
  tally: string
}

export const listStudioSources = (orgId: string, studioId: string) =>
  request<{ items: StudioSource[]; next_page_token?: string }>(
    `/api/orgs/${orgId}/studios/${studioId}/sources`,
  )

export const revokeStudioSource = (orgId: string, studioId: string, sourceId: string) =>
  requestEmpty(`/api/orgs/${orgId}/studios/${studioId}/sources/${encodeURIComponent(sourceId)}`, {
    method: 'DELETE',
  })

export const listPairingCodes = (orgId: string, studioId: string) =>
  request<{ items: PairingCode[]; next_page_token?: string }>(
    `/api/orgs/${orgId}/studios/${studioId}/pairing-codes`,
  )

export const createPairingCode = (orgId: string, studioId: string, body: { label?: string; number?: number } = {}) =>
  request<NewPairingCode>(`/api/orgs/${orgId}/studios/${studioId}/pairing-codes`, {
    method: 'POST',
    body: JSON.stringify(body),
  })

export const revokePairingCode = (orgId: string, studioId: string, codeId: string) =>
  requestEmpty(`/api/orgs/${orgId}/studios/${studioId}/pairing-codes/${encodeURIComponent(codeId)}`, {
    method: 'DELETE',
  })

/**
 * Resgate — do lado do TELEFONE, que não tem conta. É anónimo de propósito, e
 * o servidor responde o mesmo (`studio.pairing_invalid`) a código inexistente,
 * expirado, já usado, queimado ou com segredo errado: quem tenta não aprende
 * nada com a recusa.
 */
export const redeemPairingCode = (code: string, device: { model?: string; platform?: string; app_version?: string } = {}) =>
  request<Pairing>('/api/studio-pairings', { method: 'POST', body: JSON.stringify({ code, device }) })
