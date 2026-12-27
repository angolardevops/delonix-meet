import { mount, type Component } from '@dxjs/component'
import { acceptEmailVerification, acceptInvitation, acceptPasswordReset, getPublicShare } from '../src/api'
import { ApiDocsPage } from '../src/dx/pages/ApiDocsPage'
import { InvitationPage } from '../src/dx/pages/InvitationPage'
import { LegalPage } from '../src/dx/pages/LegalPage'
import { ResetPasswordPage } from '../src/dx/pages/ResetPasswordPage'
import { SharedRecordingPage } from '../src/dx/pages/SharedRecordingPage'
import { VerifyEmailPage } from '../src/dx/pages/VerifyEmailPage'
import { setLanguage } from '../src/i18n'

const went: string[] = []
const go = (where: string) => () => void went.push(where)
let unmount = () => {}
function show<P>(view: Component<P>, props: P) {
  unmount()
  unmount = mount(view, document.getElementById('app')!, props)
}

Object.assign(window, {
  went,
  setLanguage,
  leave: () => unmount(),
  show: {
    legal: () => show(LegalPage, { app: 'Marca <b>X</b>' }),
    api: () => show(ApiDocsPage, { base: location.origin }),
    share: (token: string) => show(SharedRecordingPage, { load: (pw) => getPublicShare(token, pw) }),
    verify: (token: string) => show(VerifyEmailPage, { verify: () => acceptEmailVerification(token), onContinue: go('home') }),
    reset: (token: string) => show(ResetPasswordPage, { reset: (pw) => acceptPasswordReset(token, pw), onSignIn: go('login') }),
    invite: (token: string) => show(InvitationPage, { accept: () => acceptInvitation(token), onAccepted: go('accepted') }),
  },
})
