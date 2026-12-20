import { cropImage } from "./draw-geometry.js";

function webAddress(value) {
  try {
    if (/^\/doc\/[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}(?:[?#]\S*)?$/i.test(value) && value.length <= 2048) return value;
    const url = new URL(value);
    if (["http:", "https:"].includes(url.protocol) && url.href.length <= 2048) return url.href;
  } catch {
    return null;
  }
  return null;
}

export function createDrawingImageActions({ duplicate, remove, replace }) {
  const linkDialog = document.getElementById("drawingImageLinkDialog");
  const linkInput = linkDialog.querySelector("input");
  const openLink = document.getElementById("drawingImageOpenLink");
  const removeLink = document.getElementById("drawingImageRemoveLink");
  const cropDialog = document.getElementById("drawingImageCropDialog");
  const cropForm = cropDialog.querySelector("form");
  const preview = document.getElementById("drawingCropPreview");
  const bitmap = preview.querySelector("img");
  const selection = preview.querySelector("span");
  const fields = cropForm.querySelector("fieldset");
  const inputs = [...fields.querySelectorAll("input")];
  const reset = document.getElementById("drawingCropReset");
  const apply = cropForm.querySelector('button[type="submit"]');
  const error = document.getElementById("drawingCropError");
  let linkedImage;
  let croppedImage;
  let cropStart;

  for (const dialog of [linkDialog, cropDialog]) {
    dialog.querySelector("[data-cancel]").addEventListener("click", () => dialog.close());
  }

  function setLink(address) {
    if (address === linkedImage.link) return;
    const next = { ...linkedImage };
    if (address) next.link = address;
    else delete next.link;
    replace(next);
  }

  linkInput.addEventListener("input", () => linkInput.setCustomValidity(""));
  linkDialog.querySelector("form").addEventListener("submit", event => {
    const value = linkInput.value.trim();
    const address = value && webAddress(value);
    if (value && !address) {
      event.preventDefault();
      linkInput.setCustomValidity("Enter an HTTP or HTTPS address up to 2048 characters.");
      linkInput.reportValidity();
      return;
    }
    setLink(address || undefined);
  });
  removeLink.addEventListener("click", () => {
    setLink(undefined);
    linkDialog.close();
  });

  function showLink(image) {
    linkedImage = image;
    const address = webAddress(image.link);
    linkInput.setCustomValidity("");
    linkInput.value = image.link ?? "";
    openLink.hidden = !address;
    if (address) openLink.href = address;
    else openLink.removeAttribute("href");
    removeLink.hidden = !image.link;
    linkDialog.showModal();
  }

  function updateCropPreview() {
    const [left, top, right, bottom] = inputs.map(input => input.valueAsNumber);
    const { naturalWidth: width, naturalHeight: height } = bitmap;
    const valid = inputs.every(input => input.validity.valid) && left + right < width && top + bottom < height;
    apply.disabled = !valid;
    selection.hidden = !valid;
    error.hidden = valid;
    if (!valid) {
      error.textContent = "Leave at least one pixel of the image on each axis.";
      return;
    }
    selection.style.inset = `${100 * top / height}% ${100 * right / width}% ${100 * bottom / height}% ${100 * left / width}%`;
  }

  function setInsets(insets) {
    inputs.forEach((input, index) => { input.value = insets[index]; });
    updateCropPreview();
  }

  function cropPoint(event) {
    const box = bitmap.getBoundingClientRect();
    const fraction = (position, start, span) => Math.max(0, Math.min(1, (position - start) / span));
    return [
      Math.round(fraction(event.clientX, box.left, box.width) * bitmap.naturalWidth),
      Math.round(fraction(event.clientY, box.top, box.height) * bitmap.naturalHeight),
    ];
  }

  preview.addEventListener("pointerdown", event => {
    if (event.button !== 0 || !event.isPrimary) return;
    cropStart = cropPoint(event);
    preview.setPointerCapture(event.pointerId);
  });
  preview.addEventListener("pointermove", event => {
    if (!cropStart || !preview.hasPointerCapture(event.pointerId)) return;
    const [x, y] = cropPoint(event);
    const [startX, startY] = cropStart;
    if (x === startX || y === startY) return;
    setInsets([
      Math.min(x, startX), Math.min(y, startY),
      bitmap.naturalWidth - Math.max(x, startX), bitmap.naturalHeight - Math.max(y, startY),
    ]);
  });
  preview.addEventListener("lostpointercapture", () => { cropStart = null; });
  fields.addEventListener("input", updateCropPreview);
  reset.addEventListener("click", () => setInsets([0, 0, 0, 0]));
  cropForm.addEventListener("submit", event => {
    if (apply.disabled) {
      event.preventDefault();
      return;
    }
    const insets = inputs.map(input => input.valueAsNumber);
    const before = croppedImage.crop?.insets ?? [0, 0, 0, 0];
    if (insets.every((value, index) => value === before[index])) return;
    replace(cropImage(croppedImage, { size: [bitmap.naturalWidth, bitmap.naturalHeight], insets }));
  });
  cropDialog.addEventListener("close", () => {
    croppedImage = cropStart = null;
    bitmap.removeAttribute("src");
  });

  async function showCrop(image) {
    croppedImage = image;
    preview.hidden = error.hidden = true;
    fields.disabled = reset.disabled = apply.disabled = true;
    cropDialog.showModal();
    bitmap.src = image.src;
    try {
      await bitmap.decode();
    } catch {
      if (cropDialog.open && croppedImage === image) {
        error.textContent = "The image couldn't be read.";
        error.hidden = false;
      }
      return;
    }
    if (!cropDialog.open || croppedImage !== image) return;
    const { naturalWidth: width, naturalHeight: height } = bitmap;
    inputs.forEach((input, index) => { input.max = String((index % 2 ? height : width) - 1); });
    fields.disabled = reset.disabled = preview.hidden = false;
    setInsets(image.crop?.insets ?? [0, 0, 0, 0]);
  }

  return (action, image) => {
    if (action === "duplicate") duplicate();
    else if (action === "delete") remove();
    else if (action === "link") showLink(image);
    else if (action === "crop") showCrop(image);
  };
}
