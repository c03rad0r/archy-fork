import { describe, it, expect, vi, beforeEach } from 'vitest'
import { sanitizePath } from '../filebrowser-client'

const mockFetch = vi.fn()
vi.stubGlobal('fetch', mockFetch)

// FileBrowserClient reads window.location.origin in constructor, so stub it
Object.defineProperty(window, 'location', {
  value: { origin: 'http://localhost', protocol: 'http:', hostname: 'localhost', pathname: '/app/filebrowser' },
  writable: true,
})

// Import after stubs
const { fileBrowserClient } = await import('../filebrowser-client')

function jsonResponse(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText: status === 200 ? 'OK' : 'Error',
    json: () => Promise.resolve(body),
    text: () => Promise.resolve(typeof body === 'string' ? body : JSON.stringify(body)),
    blob: () => Promise.resolve(new Blob([JSON.stringify(body)])),
    // A real File Browser JSON response carries this; listDirectory now guards
    // on it (B4) to detect the SPA-fallback HTML / 502 cases.
    headers: new Headers({ 'content-type': 'application/json' }),
    redirected: false,
    type: 'basic' as ResponseType,
    url: '',
    clone: () => jsonResponse(body, status),
    body: null,
    bodyUsed: false,
    arrayBuffer: () => Promise.resolve(new ArrayBuffer(0)),
    formData: () => Promise.resolve(new FormData()),
    bytes: () => Promise.resolve(new Uint8Array()),
  }
}

/** Set up authenticated state — bypasses jsdom cookie path restrictions */
function setAuthenticated() {
  ;(fileBrowserClient as any)._authenticated = true
  document.cookie = 'auth=test-token'
}

describe('FileBrowserClient', () => {
  beforeEach(() => {
    mockFetch.mockReset()
    ;(fileBrowserClient as any)._authenticated = false
    ;(fileBrowserClient as any)._lastLoginFailure = 0
    document.cookie = 'auth=; expires=Thu, 01 Jan 1970 00:00:00 GMT'
  })

  it('refuses a redirected login response before making a downloadable blob', async () => {
    setAuthenticated()
    const response = { ...jsonResponse('<html>Login</html>'), redirected: true, blob: vi.fn() }
    const original = URL.createObjectURL
    URL.createObjectURL = vi.fn(() => 'blob:should-not-be-created')
    try {
      mockFetch.mockResolvedValueOnce(response)
      await expect(fileBrowserClient.fetchBlobUrl('/photo.jpg')).rejects.toThrow('redirected')
      expect(mockFetch).toHaveBeenCalledWith(expect.stringContaining('/api/raw/photo.jpg'), expect.objectContaining({ redirect: 'error' }))
      expect(response.blob).not.toHaveBeenCalled()
      expect(URL.createObjectURL).not.toHaveBeenCalled()
    } finally { URL.createObjectURL = original }
  })

  it('propagates cancellation and refuses a blob after cancelled body completion', async () => {
    setAuthenticated()
    const controller = new AbortController()
    const original = URL.createObjectURL
    URL.createObjectURL = vi.fn(() => 'blob:cancelled')
    try {
      mockFetch.mockResolvedValueOnce({ ...jsonResponse(null), blob: async () => { controller.abort(); return new Blob(['partial']) } })
      await expect(fileBrowserClient.fetchBlobUrl('/photo.jpg', controller.signal)).rejects.toMatchObject({ name: 'AbortError' })
      expect(mockFetch).toHaveBeenCalledWith(expect.any(String), expect.objectContaining({ signal: controller.signal }))
      expect(URL.createObjectURL).not.toHaveBeenCalled()
    } finally { URL.createObjectURL = original }
  })

  it('preserves redirect refusal across automatic credential refresh', async () => {
    setAuthenticated()
    mockFetch.mockResolvedValueOnce(jsonResponse({}, 401))
    mockFetch.mockResolvedValueOnce(jsonResponse({ result: { token: 'fresh-token' } }))
    mockFetch.mockRejectedValueOnce(new TypeError('Redirect refused'))
    await expect(fileBrowserClient.fetchBlobUrl('/photo.jpg')).rejects.toThrow('Redirect refused')
    const rawCalls = mockFetch.mock.calls.filter(([url]) => String(url).includes('/api/raw/'))
    expect(rawCalls).toHaveLength(2)
    for (const [, options] of rawCalls) expect(options.redirect).toBe('error')
  })

  it('preserves genuine HTML bytes from the nonredirected raw route', async () => {
    setAuthenticated()
    const html = new Blob(['<!doctype html><title>Saved page</title>'], { type: 'text/html' })
    const original = URL.createObjectURL
    URL.createObjectURL = vi.fn(() => 'blob:fixture-html')
    try {
      mockFetch.mockResolvedValueOnce({ ...jsonResponse(null), headers: new Headers({ 'content-type': 'text/html' }), blob: async () => html })
      await expect(fileBrowserClient.fetchBlobUrl('/saved.html')).resolves.toBe('blob:fixture-html')
      expect(URL.createObjectURL).toHaveBeenCalledWith(html)
    } finally { URL.createObjectURL = original }
  })

  it('allows a failed network login to recover immediately instead of caching an auth rejection', async () => {
    ;(fileBrowserClient as any)._lastLoginFailure = 0
    mockFetch.mockRejectedValueOnce(new TypeError('Network disconnected'))
    await expect(fileBrowserClient.listDirectory('/')).rejects.toBeInstanceOf(TypeError)
    mockFetch.mockResolvedValueOnce(jsonResponse({ result: { token: 'reconnected-token' } }))
    mockFetch.mockResolvedValueOnce(jsonResponse({ items: [] }))
    await expect(fileBrowserClient.listDirectory('/')).resolves.toEqual([])
  })

  it('keeps an interrupted refresh retryable when another screen requests login concurrently', async () => {
    let disconnect!: (error: Error) => void
    mockFetch.mockImplementationOnce(() => new Promise((_resolve, reject) => { disconnect = reject }))
    const listing = fileBrowserClient.listDirectory('/')
    const assertion = expect(listing).rejects.toBeInstanceOf(TypeError)
    disconnect(new TypeError('Connection reset'))
    let second!: Promise<boolean>
    mockFetch.mockResolvedValue(jsonResponse({ result: { token: 'reconnected-token' } }))
    queueMicrotask(() => { second = fileBrowserClient.login() })
    await assertion
    await second
  })

  it('encodes literal filename punctuation for listing, reading and deleting', async () => {
    setAuthenticated()
    mockFetch.mockResolvedValue(jsonResponse({ items: [] }))
    const path = '/a + 100% ? # ü.txt'
    const encoded = '/a%20%2B%20100%25%20%3F%20%23%20%C3%BC.txt'
    await fileBrowserClient.listDirectory(path)
    expect(mockFetch.mock.calls[0]![0]).toContain('/app/filebrowser/api/resources' + encoded)
    await fileBrowserClient.deleteItem(path)
    expect(mockFetch.mock.calls[1]![0]).toContain('/app/filebrowser/api/resources' + encoded)
    expect(fileBrowserClient.downloadUrl(path)).toContain('/app/filebrowser/api/raw' + encoded)
    expect(await fileBrowserClient.streamUrl(path)).toContain('/app/filebrowser/api/raw' + encoded)
  })

  describe('login', () => {
    it('authenticates via backend RPC and stores token', async () => {
      mockFetch.mockResolvedValueOnce(jsonResponse({ result: { token: 'jwt-token-123' } }))

      const result = await fileBrowserClient.login()

      expect(result).toBe(true)
      expect(fileBrowserClient.isAuthenticated).toBe(true)
      expect(mockFetch).toHaveBeenCalledWith(
        '/rpc/v1',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ method: 'app.filebrowser-token' }),
        }),
      )
    })

    it('returns false on failed login', async () => {
      mockFetch.mockResolvedValueOnce(jsonResponse(null, 403))

      const result = await fileBrowserClient.login()

      expect(result).toBe(false)
    })

    it('returns false on network error', async () => {
      mockFetch.mockRejectedValueOnce(new Error('Network error'))

      const result = await fileBrowserClient.login()

      expect(result).toBe(false)
    })
  })

  describe('listDirectory', () => {
    it('lists items in a directory', async () => {
      setAuthenticated()

      const mockItems = {
        items: [
          { name: 'photos', path: '/photos', size: 0, modified: '2026-01-01', isDir: true, type: '', extension: '' },
          { name: 'readme.txt', path: '/readme.txt', size: 1024, modified: '2026-01-01', isDir: false, type: '', extension: 'txt' },
        ],
        numDirs: 1,
        numFiles: 1,
        sorting: { by: 'name', asc: true },
      }
      mockFetch.mockResolvedValueOnce(jsonResponse(mockItems))

      const items = await fileBrowserClient.listDirectory('/')

      expect(items).toHaveLength(2)
      expect(items[0]!.name).toBe('photos')
      expect(items[1]!.extension).toBe('txt')
    })

    it('adds leading slash if missing', async () => {
      setAuthenticated()

      mockFetch.mockResolvedValueOnce(jsonResponse({ items: [], numDirs: 0, numFiles: 0, sorting: { by: 'name', asc: true } }))

      await fileBrowserClient.listDirectory('photos')

      const [url] = mockFetch.mock.calls[mockFetch.mock.calls.length - 1]!
      expect(url).toContain('/api/resources/photos')
    })

    it('throws on non-OK response', async () => {
      setAuthenticated()

      mockFetch.mockResolvedValueOnce(jsonResponse(null, 404))

      await expect(fileBrowserClient.listDirectory('/missing')).rejects.toThrow('File Browser is not available (HTTP 404)')
    })

    it('throws a friendly error when File Browser is absent and nginx serves the SPA (B4)', async () => {
      setAuthenticated()

      // 200 but text/html (SPA index.html fallback) — res.json() would throw the
      // opaque "Unexpected token '<'"; the guard must surface a friendly message.
      const htmlResponse = {
        ...jsonResponse('<!doctype html><html></html>'),
        headers: new Headers({ 'content-type': 'text/html' }),
      } as Response
      mockFetch.mockResolvedValueOnce(htmlResponse)

      await expect(fileBrowserClient.listDirectory('/')).rejects.toThrow('File Browser is not available')
    })
  })

  describe('downloadFile cleanup', () => {
    for (const outcome of ['success', 'click failure', 'cancelled'] as const) {
      it(`cleans up the download URL and anchor on ${outcome}`, async () => {
        const controller = new AbortController()
        const fetchBlob = vi.spyOn(fileBrowserClient, 'fetchBlobUrl').mockImplementation(async () => {
          if (outcome === 'cancelled') controller.abort()
          return 'blob:download-fixture'
        })
        const originalRevoke = URL.revokeObjectURL
        const revoke = vi.fn()
        URL.revokeObjectURL = revoke
        let anchor: HTMLAnchorElement | undefined
        const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (this: HTMLAnchorElement) {
          anchor = this
          expect(this.isConnected).toBe(true)
          expect(this.download).toBe('report #.pdf')
          expect(this.getAttribute('href')).toBe('blob:download-fixture')
          if (outcome === 'click failure') throw new Error('Click failed')
        })
        try {
          const job = fileBrowserClient.downloadFile('/docs/report #.pdf', controller.signal)
          if (outcome === 'cancelled') await expect(job).rejects.toMatchObject({ name: 'AbortError' })
          else if (outcome === 'click failure') await expect(job).rejects.toThrow('Click failed')
          else await job
          expect(fetchBlob).toHaveBeenCalledWith('/docs/report #.pdf', controller.signal)
          expect(click).toHaveBeenCalledTimes(outcome === 'cancelled' ? 0 : 1)
          expect(anchor?.isConnected ?? false).toBe(false)
          expect(document.querySelector('a[download]')).toBeNull()
          expect(revoke).toHaveBeenCalledExactlyOnceWith('blob:download-fixture')
        } finally {
          anchor?.remove()
          click.mockRestore(); fetchBlob.mockRestore(); URL.revokeObjectURL = originalRevoke
        }
      })
    }
  })

  describe('downloadUrl', () => {
    it('constructs download URL for file path', async () => {
      const url = fileBrowserClient.downloadUrl('/photos/sunset.jpg')

      expect(url).toContain('/api/raw/photos/sunset.jpg')
    })

    it('adds leading slash if missing', async () => {
      const url = fileBrowserClient.downloadUrl('file.txt')

      expect(url).toContain('/api/raw/file.txt')
    })
  })

  describe('upload', () => {
    it('uploads a file to the correct path', async () => {
      setAuthenticated()

      mockFetch.mockResolvedValueOnce(jsonResponse(null, 200))
      const file = new File(['hello'], 'test.txt', { type: 'text/plain' })

      await fileBrowserClient.upload('/documents', file)

      const [url, init] = mockFetch.mock.calls[mockFetch.mock.calls.length - 1]!
      expect(url).toContain('/api/resources/documents/test.txt')
      expect(url).toContain('override=true')
      expect(init.method).toBe('POST')
      expect(init.body).toBe(file)
    })

    it('throws on upload failure', async () => {
      setAuthenticated()

      mockFetch.mockResolvedValueOnce(jsonResponse('Disk full', 507))
      const file = new File(['data'], 'big.bin')

      await expect(fileBrowserClient.upload('/', file)).rejects.toThrow('Upload failed (507)')
    })
  })

  describe('createFolder', () => {
    it('creates a folder at the correct path', async () => {
      setAuthenticated()

      mockFetch.mockResolvedValueOnce(jsonResponse(null, 200))

      await fileBrowserClient.createFolder('/documents', 'photos')

      const [url, init] = mockFetch.mock.calls[mockFetch.mock.calls.length - 1]!
      expect(url).toContain('/api/resources/documents/photos/')
      expect(init.method).toBe('POST')
    })

    it('throws on failure', async () => {
      setAuthenticated()

      mockFetch.mockResolvedValueOnce(jsonResponse(null, 500))

      await expect(fileBrowserClient.createFolder('/', 'test')).rejects.toThrow('Create folder failed: 500')
    })
  })

  describe('deleteItem', () => {
    it('sends DELETE request for the item', async () => {
      setAuthenticated()

      mockFetch.mockResolvedValueOnce(jsonResponse(null, 200))

      await fileBrowserClient.deleteItem('/photos/old.jpg')

      const [url, init] = mockFetch.mock.calls[mockFetch.mock.calls.length - 1]!
      expect(url).toContain('/api/resources/photos/old.jpg')
      expect(init.method).toBe('DELETE')
    })

    it('throws on failure', async () => {
      setAuthenticated()

      mockFetch.mockResolvedValueOnce(jsonResponse(null, 403))

      await expect(fileBrowserClient.deleteItem('/protected')).rejects.toThrow('Delete failed: 403')
    })
  })

  describe('getUsage', () => {
    it('counts nested files without counting directory metadata as file bytes', async () => {
      setAuthenticated()

      const mockData = {
        items: [
          { name: 'photos', path: '/photos', size: 4096, modified: '2026-01-01', isDir: true, type: '', extension: '' },
          { name: 'file1.txt', path: '/file1.txt', size: 500, modified: '2026-01-01', isDir: false, type: '', extension: 'txt' },
          { name: 'file2.jpg', path: '/photos/file2.jpg', size: 1500, modified: '2026-01-01', isDir: false, type: '', extension: 'jpg' },
        ],
        numDirs: 1,
        numFiles: 2,
        sorting: { by: 'name', asc: true },
      }
      mockFetch.mockResolvedValueOnce(jsonResponse(mockData.items))

      const usage = await fileBrowserClient.getUsage()

      expect(usage.totalSize).toBe(2000)
      expect(usage.folderCount).toBe(1)
      expect(usage.fileCount).toBe(2)
      expect(mockFetch.mock.calls[0]?.[0]).toContain('/api/resources/recursive/')
    })

    it('does not report an empty library when the request fails', async () => {
      setAuthenticated()

      mockFetch.mockResolvedValueOnce(jsonResponse(null, 500))

      await expect(fileBrowserClient.getUsage()).rejects.toThrow('File storage usage is unavailable')
    })
  })

  describe('isTextFile', () => {
    it('identifies text file extensions', () => {
      expect(fileBrowserClient.isTextFile('readme.md')).toBe(true)
      expect(fileBrowserClient.isTextFile('config.json')).toBe(true)
      expect(fileBrowserClient.isTextFile('script.py')).toBe(true)
      expect(fileBrowserClient.isTextFile('main.rs')).toBe(true)
      expect(fileBrowserClient.isTextFile('style.css')).toBe(true)
    })

    it('returns false for binary files', () => {
      expect(fileBrowserClient.isTextFile('photo.jpg')).toBe(false)
      expect(fileBrowserClient.isTextFile('video.mp4')).toBe(false)
      expect(fileBrowserClient.isTextFile('archive.zip')).toBe(false)
    })
  })

  describe('rename', () => {
    it('sends PATCH request with new destination', async () => {
      setAuthenticated()

      mockFetch.mockResolvedValueOnce(jsonResponse(null, 200))

      await fileBrowserClient.rename('/photos/old.jpg', 'new.jpg')

      const [url, init] = mockFetch.mock.calls[mockFetch.mock.calls.length - 1]!
      expect(url).toContain('/api/resources/photos/old.jpg')
      expect(init.method).toBe('PATCH')
      expect(JSON.parse(init.body)).toEqual({ destination: '/photos/new.jpg' })
    })

    it('throws on rename failure', async () => {
      setAuthenticated()

      mockFetch.mockResolvedValueOnce(jsonResponse(null, 409))

      await expect(fileBrowserClient.rename('/a.txt', 'b.txt')).rejects.toThrow('Rename failed: 409')
    })
  })
})

describe('sanitizePath', () => {
  it('returns / for empty path', () => {
    expect(sanitizePath('')).toBe('/')
  })

  it('preserves simple paths', () => {
    expect(sanitizePath('/photos')).toBe('/photos')
    expect(sanitizePath('/docs/readme.md')).toBe('/docs/readme.md')
  })

  it('adds leading slash', () => {
    expect(sanitizePath('photos/image.jpg')).toBe('/photos/image.jpg')
  })

  it('resolves . segments', () => {
    expect(sanitizePath('/photos/./image.jpg')).toBe('/photos/image.jpg')
  })

  it('resolves .. segments', () => {
    expect(sanitizePath('/photos/../etc/passwd')).toBe('/etc/passwd')
  })

  it('prevents traversal past root', () => {
    expect(sanitizePath('/../../../etc/passwd')).toBe('/etc/passwd')
    expect(sanitizePath('/../../..')).toBe('/')
  })

  it('handles multiple consecutive .. at root', () => {
    expect(sanitizePath('/../../../etc/shadow')).toBe('/etc/shadow')
  })

  it('handles mixed . and .. segments', () => {
    expect(sanitizePath('/a/./b/../c')).toBe('/a/c')
  })

  it('removes trailing slashes in segments', () => {
    expect(sanitizePath('/photos//image.jpg')).toBe('/photos/image.jpg')
  })
})

describe('upload transport progress and cancellation', () => {
  class UploadXHR {
    static instances: UploadXHR[] = []
    upload = { onprogress: null as ((e: { loaded: number }) => void) | null }
    onload: (() => void) | null = null
    onabort: (() => void) | null = null
    onerror: (() => void) | null = null
    status = 200
    withCredentials = false
    contentType = 'application/json'
    open = vi.fn(); setRequestHeader = vi.fn(); send = vi.fn()
    abort = vi.fn(() => this.onabort?.())
    getResponseHeader() { return this.contentType }
    constructor() { UploadXHR.instances.push(this) }
  }
  beforeEach(() => { setAuthenticated(); UploadXHR.instances = []; vi.stubGlobal('XMLHttpRequest', UploadXHR) })
  it('sends the file bytes, escapes folder names, and waits for server acceptance after 100%', async () => {
    const controller = new AbortController(); const onProgress = vi.fn()
    const file = new File(['data'], 'a #.txt')
    let complete = false
    const job = fileBrowserClient.upload('/folder #1', file, { signal: controller.signal, onProgress }).then(() => { complete = true })
    await Promise.resolve(); await Promise.resolve()
    const xhr = UploadXHR.instances[0]!
    expect(xhr.open).toHaveBeenCalledWith('POST', expect.stringMatching(/\/app\/filebrowser\/api\/resources\/folder%20%231\/a%20%23.txt\?override=true$/))
    expect(xhr.send).toHaveBeenCalledWith(file)
    xhr.upload.onprogress?.({ loaded: 4 }); expect(onProgress).toHaveBeenCalledWith(4)
    expect(complete).toBe(false)
    xhr.onload?.(); await job; expect(complete).toBe(true)
  })
  it('cancels the actual request and refuses HTML masquerading as upload success', async () => {
    const controller = new AbortController()
    const job = fileBrowserClient.upload('/', new File(['x'], 'f'), { signal: controller.signal, onProgress: vi.fn() })
    await Promise.resolve(); await Promise.resolve()
    controller.abort(); await expect(job).rejects.toMatchObject({ name: 'AbortError' })
    expect(UploadXHR.instances[0]!.abort).toHaveBeenCalled()
    const next = fileBrowserClient.upload('/', new File(['x'], 'f'), { signal: new AbortController().signal, onProgress: vi.fn() })
    await Promise.resolve(); await Promise.resolve()
    const xhr = UploadXHR.instances[1]!; xhr.contentType = 'text/html'; xhr.onload?.()
    await expect(next).rejects.toThrow('login page')
  })
})
