import { mount } from '@dxjs/component'
import { LivePage } from '../src/dx/pages/LivePage'
import { watchLivePage } from '../src/api'
import '../src/i18n'

const unmount = mount(LivePage, document.getElementById('app')!, {
  load: (s) => watchLivePage('0a1b', s),
  onSignIn: () => Object.assign(window, { signedIn: true }),
  pollSeconds: 0.5,
})
Object.assign(window, { unmount })
