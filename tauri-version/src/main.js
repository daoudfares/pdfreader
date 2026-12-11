import * as pdfjsLib from 'pdfjs-dist';
import workerSrc from 'pdfjs-dist/build/pdf.worker.mjs?url';
import rendererSrc from 'pdfjs-dist/build/pdf.renderer.mjs?url';
import 'pdfjs-dist/web/pdf_viewer.css';
import './style.css';

// pdf_viewer.mjs reads the library from globalThis.pdfjsLib while it is being
// evaluated, so it can only be loaded once the global is set.
globalThis.pdfjsLib = pdfjsLib;
const { EventBus, FindState, LinkTarget, PDFFindController, PDFLinkService, PDFViewer } =
  await import('pdfjs-dist/web/pdf_viewer.mjs');

pdfjsLib.GlobalWorkerOptions.workerSrc = workerSrc;
pdfjsLib.GlobalWorkerOptions.rendererSrc = rendererSrc;

// Filled by scripts/copy-assets.mjs.
const ASSETS = `${import.meta.env.BASE_URL}pdfjs/`;
const THUMB_WIDTH = 140;
// Wheel distance (in pixels) that makes one zoom step with Ctrl pressed.
const WHEEL_ZOOM_STEP = 30;

const el = Object.fromEntries(Array.from(document.querySelectorAll('[id]'), (node) => [node.id, node]));

const eventBus = new EventBus();
const linkService = new PDFLinkService({ eventBus, externalLinkTarget: LinkTarget.BLANK });
const findController = new PDFFindController({ eventBus, linkService });
const viewer = new PDFViewer({
  container: el.viewerContainer,
  viewer: el.viewer,
  eventBus,
  linkService,
  findController,
});
linkService.setViewer(viewer);

let pdfDoc = null;
let currentTask = null;
let openSeq = 0;
let thumbObserver = null;

// ---------------------------------------------------------------- Opening

function openFile(file) {
  if (file) {
    openPdf(file.name, () => file.arrayBuffer());
  }
}

// `loadBytes` returns (a promise of) the file content as an ArrayBuffer.
async function openPdf(name, loadBytes) {
  // Only the most recent request may replace the document on screen.
  const seq = ++openSeq;
  let task = null;
  let cancelled = false;
  try {
    const data = new Uint8Array(await loadBytes());
    task = pdfjsLib.getDocument({
      data,
      cMapUrl: `${ASSETS}cmaps/`,
      standardFontDataUrl: `${ASSETS}standard_fonts/`,
      wasmUrl: `${ASSETS}wasm/`,
      iccUrl: `${ASSETS}iccs/`,
    });
    task.onPassword = (updatePassword, reason) => {
      const password = prompt(
        reason === pdfjsLib.PasswordResponses.INCORRECT_PASSWORD
          ? 'Mot de passe incorrect. Réessayez :'
          : 'Ce document est protégé. Mot de passe :'
      );
      if (password === null) {
        cancelled = true;
        updatePassword(new Error('Password prompt cancelled.'));
      } else {
        updatePassword(password);
      }
    };
    const doc = await task.promise;
    if (seq !== openSeq) {
      task.destroy();
      return;
    }
    const previousTask = currentTask;
    currentTask = task;
    showDocument(doc, name);
    previousTask?.destroy();
  } catch (error) {
    task?.destroy();
    if (seq === openSeq && !cancelled) {
      console.error(error);
      showError(`Impossible d'ouvrir « ${name} » : ${describeError(error)}`);
    }
  }
}

function describeError(error) {
  // The desktop side reports a file it could not read as plain text.
  if (typeof error === 'string') {
    return error;
  }
  switch (error?.name) {
    case 'InvalidPDFException':
      return "ce n'est pas un fichier PDF valide.";
    case 'PasswordException':
      return 'mot de passe requis.';
    default:
      return error?.message || 'erreur inconnue.';
  }
}

function showDocument(doc, name) {
  pdfDoc = doc;
  viewer.setDocument(doc);
  linkService.setDocument(doc);

  document.title = `${name} – Lecteur PDF`;
  desktop?.setWindowTitle(document.title);
  document.body.classList.add('has-doc');
  el.docControls.disabled = false;
  el.pageNumber.max = doc.numPages;
  el.pageCount.textContent = `/ ${doc.numPages}`;
  el.findInput.value = '';
  el.findInput.classList.remove('not-found');
  el.findCount.textContent = '';

  buildThumbnails(doc);
  showPageNumber(1);
  el.viewerContainer.focus();
}

let toastTimer = 0;
function showError(message) {
  el.toast.textContent = message;
  el.toast.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => {
    el.toast.hidden = true;
  }, 6000);
}

el.openButton.addEventListener('click', () => el.fileInput.click());
el.fileInput.addEventListener('change', () => {
  openFile(el.fileInput.files[0]);
  // Lets the same file be picked again.
  el.fileInput.value = '';
});

// ---------------------------------------------------------------- Desktop app

// The same page also runs in a plain browser (`npm run dev`), without Tauri.
const desktop = '__TAURI_INTERNALS__' in window ? await import('./desktop.js') : null;
desktop?.initDesktop({ openPdf, viewerElement: el.viewer });

// ---------------------------------------------------------------- Drag and drop

const hasFiles = (event) => event.dataTransfer?.types.includes('Files');
let dragDepth = 0;

function endDrag() {
  dragDepth = 0;
  document.body.classList.remove('dragging');
}

window.addEventListener('dragenter', (event) => {
  if (hasFiles(event)) {
    dragDepth++;
    document.body.classList.add('dragging');
  }
});
window.addEventListener('dragleave', (event) => {
  if (hasFiles(event) && --dragDepth <= 0) {
    endDrag();
  }
});
window.addEventListener('dragover', (event) => {
  if (hasFiles(event)) {
    event.preventDefault();
  }
});
window.addEventListener('drop', (event) => {
  if (hasFiles(event)) {
    event.preventDefault();
    endDrag();
    openFile(event.dataTransfer.files[0]);
  }
});

// ---------------------------------------------------------------- Pages

function showPageNumber(pageNumber) {
  el.pageNumber.value = pageNumber;
  el.prevPage.disabled = pageNumber <= 1;
  el.nextPage.disabled = pageNumber >= pdfDoc.numPages;

  el.sidebar.querySelector('.current')?.classList.remove('current');
  const thumb = el.sidebar.children[pageNumber - 1];
  thumb?.classList.add('current');
  if (!el.sidebar.hidden) {
    thumb?.scrollIntoView({ block: 'nearest' });
  }
}

eventBus.on('pagechanging', ({ pageNumber }) => showPageNumber(pageNumber));

el.prevPage.addEventListener('click', () => viewer.previousPage());
el.nextPage.addEventListener('click', () => viewer.nextPage());
el.pageNumber.addEventListener('change', () => {
  const pageNumber = el.pageNumber.valueAsNumber;
  if (Number.isInteger(pageNumber) && pageNumber >= 1 && pageNumber <= pdfDoc.numPages) {
    viewer.currentPageNumber = pageNumber;
  } else {
    el.pageNumber.value = viewer.currentPageNumber;
  }
});

// ---------------------------------------------------------------- Zoom and rotation

eventBus.on('pagesinit', () => {
  viewer.currentScaleValue = 'auto';
});

eventBus.on('scalechanging', ({ scale, presetValue }) => {
  const value = presetValue ?? String(scale);
  const isListed = Array.from(el.zoomSelect.options).some(
    (option) => option !== el.zoomCustom && option.value === value
  );
  if (isListed) {
    el.zoomSelect.value = value;
  } else {
    el.zoomCustom.textContent = `${Math.round(scale * 100)} %`;
    el.zoomSelect.value = el.zoomCustom.value;
  }
});

// The viewer does not refit the page by itself when its container changes
// size (window resized, sidebar toggled).
new ResizeObserver(() => {
  const value = viewer.currentScaleValue;
  if (['auto', 'page-width', 'page-fit'].includes(value)) {
    viewer.currentScaleValue = value;
  }
}).observe(el.viewerContainer, { box: 'border-box' });

el.zoomSelect.addEventListener('change', () => {
  viewer.currentScaleValue = el.zoomSelect.value;
});
el.zoomIn.addEventListener('click', () => viewer.increaseScale());
el.zoomOut.addEventListener('click', () => viewer.decreaseScale());
el.rotate.addEventListener('click', () => {
  viewer.pagesRotation = (viewer.pagesRotation + 90) % 360;
});

let wheelDistance = 0;
el.viewerContainer.addEventListener(
  'wheel',
  (event) => {
    if (!event.ctrlKey && !event.metaKey) {
      return;
    }
    event.preventDefault();
    // A mouse notch is a full step; touchpad pinches send many small deltas
    // that add up to one.
    const delta =
      event.deltaMode === WheelEvent.DOM_DELTA_PIXEL
        ? Math.max(-WHEEL_ZOOM_STEP, Math.min(WHEEL_ZOOM_STEP, event.deltaY))
        : Math.sign(event.deltaY) * WHEEL_ZOOM_STEP;
    wheelDistance += delta;
    if (Math.abs(wheelDistance) < WHEEL_ZOOM_STEP) {
      return;
    }
    viewer.updateScale({
      steps: wheelDistance < 0 ? 1 : -1,
      origin: [event.clientX, event.clientY],
    });
    wheelDistance = 0;
  },
  { passive: false }
);

// ---------------------------------------------------------------- Search

function find(type = '', findPrevious = false) {
  eventBus.dispatch('find', {
    source: window,
    type,
    query: el.findInput.value,
    caseSensitive: false,
    entireWord: false,
    highlightAll: true,
    findPrevious,
    matchDiacritics: false,
  });
}

function showFindState({ state, matchesCount: { current, total } }) {
  const notFound = state === FindState.NOT_FOUND && el.findInput.value !== '';
  el.findInput.classList.toggle('not-found', notFound);
  if (notFound) {
    el.findCount.textContent = 'Aucun résultat';
  } else {
    el.findCount.textContent = total ? `${current} / ${total}` : '';
  }
}

eventBus.on('updatefindcontrolstate', showFindState);
eventBus.on('updatefindmatchescount', ({ matchesCount }) => {
  if (matchesCount.total) {
    showFindState({ state: FindState.FOUND, matchesCount });
  }
});

el.findInput.addEventListener('input', () => find());
el.findInput.addEventListener('keydown', (event) => {
  if (event.key === 'Enter') {
    find('again', event.shiftKey);
  } else if (event.key === 'Escape') {
    el.findInput.value = '';
    find();
    el.viewerContainer.focus();
  }
});
el.findNext.addEventListener('click', () => find('again', false));
el.findPrev.addEventListener('click', () => find('again', true));

// ---------------------------------------------------------------- Thumbnails

function buildThumbnails(doc) {
  thumbObserver?.disconnect();
  // Thumbnails are drawn only when they come near the visible part of the
  // sidebar; a hidden sidebar draws nothing.
  thumbObserver = new IntersectionObserver(
    (entries) => {
      for (const entry of entries) {
        if (entry.isIntersecting) {
          thumbObserver.unobserve(entry.target);
          renderThumbnail(doc, entry.target);
        }
      }
    },
    { root: el.sidebar, rootMargin: '400px 0px' }
  );

  const thumbs = [];
  for (let pageNumber = 1; pageNumber <= doc.numPages; pageNumber++) {
    const thumb = document.createElement('button');
    thumb.type = 'button';
    thumb.className = 'thumb';
    thumb.title = `Page ${pageNumber}`;
    thumb.dataset.page = pageNumber;

    const frame = document.createElement('span');
    frame.className = 'thumb-page';
    const label = document.createElement('span');
    label.textContent = pageNumber;
    thumb.append(frame, label);

    thumbs.push(thumb);
    thumbObserver.observe(thumb);
  }
  el.sidebar.replaceChildren(...thumbs);
}

async function renderThumbnail(doc, thumb) {
  try {
    const page = await doc.getPage(Number(thumb.dataset.page));
    const unscaled = page.getViewport({ scale: 1 });
    const viewport = page.getViewport({
      scale: (THUMB_WIDTH * window.devicePixelRatio) / unscaled.width,
    });
    const canvas = document.createElement('canvas');
    canvas.width = Math.round(viewport.width);
    canvas.height = Math.round(viewport.height);
    await page.render({ canvas, viewport }).promise;

    const frame = thumb.firstElementChild;
    frame.style.aspectRatio = `${canvas.width} / ${canvas.height}`;
    frame.append(canvas);
  } catch (error) {
    // Rendering is expected to fail when another document replaced this one.
    if (doc === pdfDoc) {
      console.error(error);
    }
  }
}

el.sidebar.addEventListener('click', (event) => {
  const thumb = event.target.closest('.thumb');
  if (thumb) {
    viewer.currentPageNumber = Number(thumb.dataset.page);
  }
});

el.sidebarToggle.addEventListener('click', () => {
  el.sidebar.hidden = !el.sidebar.hidden;
  el.sidebarToggle.setAttribute('aria-pressed', String(!el.sidebar.hidden));
  if (!el.sidebar.hidden) {
    el.sidebar.querySelector('.current')?.scrollIntoView({ block: 'center' });
  }
});

// ---------------------------------------------------------------- Keyboard

window.addEventListener('keydown', (event) => {
  if ((event.ctrlKey || event.metaKey) && !event.altKey) {
    switch (event.key.toLowerCase()) {
      case 'o':
        event.preventDefault();
        el.fileInput.click();
        break;
      case 'f':
        if (pdfDoc) {
          event.preventDefault();
          el.findInput.focus();
          el.findInput.select();
        }
        break;
      case '+':
      case '=':
        event.preventDefault();
        viewer.increaseScale();
        break;
      case '-':
        event.preventDefault();
        viewer.decreaseScale();
        break;
      case '0':
        event.preventDefault();
        viewer.currentScaleValue = 'auto';
        break;
    }
    return;
  }

  // Left/right turn pages unless they are needed to type or to scroll sideways.
  const typing = event.target instanceof Element && event.target.closest('input, select');
  const scrollsSideways = el.viewerContainer.scrollWidth > el.viewerContainer.clientWidth;
  if (typing || scrollsSideways || event.altKey) {
    return;
  }
  if (event.key === 'ArrowLeft') {
    viewer.previousPage();
  } else if (event.key === 'ArrowRight') {
    viewer.nextPage();
  }
});
