import { mount } from '@dxjs/component'
import { StatusPage } from '../src/dx/pages/StatusPage'
import { setLanguage } from '../src/i18n'
import { serverStatus } from '../src/api'

const host = document.getElementById('app')!
const unmount = mount(StatusPage, host, { load: serverStatus, intervalSeconds: 0.3 })
Object.assign(window, { unmount, setLanguage })
