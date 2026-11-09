import katex from 'katex'
import * as pdfjs from 'pdfjs-dist'

export const katexVersion = katex.version

/** Browser fixture uses the actual patched package and its real worker. */
export async function extractPdf(url: string) {
  const task = pdfjs.getDocument({ url })
  try {
    const document = await task.promise
    const page = await document.getPage(1)
    const content = await page.getTextContent()
    return { version: pdfjs.version, text: content.items.map(item => 'str' in item ? item.str : '').join(' ') }
  } finally { await task.destroy() }
}
