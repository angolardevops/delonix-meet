/**
 * Tocar uma playlist HLS num `<video>`.
 *
 * O iPhone toca HLS sozinho e não tem `MediaSource`; os outros precisam do
 * hls.js, que só se descarrega aqui. Sem worker: a CSP deixa, mas um TS de uma
 * só qualidade não o justifica.
 */
export function playHls(video: HTMLVideoElement, url: string, onFail: () => void): () => void {
  let stop = () => {}
  let gone = false
  const fail = () => {
    if (!gone) onFail()
  }
  // O arranque automático só é permitido sem som; recusado, ficam os controlos.
  const start = () => void video.play().catch(() => {})

  if (!('MediaSource' in window)) {
    video.addEventListener('error', fail)
    video.src = url
    start()
    stop = () => {
      video.removeEventListener('error', fail)
      video.removeAttribute('src')
      video.load()
    }
  } else {
    void import('hls.js/light').then(({ default: Hls }) => {
      if (gone) return
      const hls = new Hls({ enableWorker: false })
      let recovered = false
      hls.on(Hls.Events.MANIFEST_PARSED, start)
      hls.on(Hls.Events.ERROR, (_, e) => {
        if (!e.fatal) return
        if (e.type === Hls.ErrorTypes.MEDIA_ERROR && !recovered) {
          recovered = true
          hls.recoverMediaError()
        } else fail()
      })
      hls.loadSource(url)
      hls.attachMedia(video)
      stop = () => hls.destroy()
    }, fail)
  }
  return () => {
    gone = true
    stop()
  }
}
