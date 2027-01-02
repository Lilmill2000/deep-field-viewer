<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Preview;

use GdImage;
use OCA\DfvPreviews\Service\EngineAnswer;
use OCP\IImage;
use OCP\IStreamImage;

/**
 * The server's finished picture on its way to Nextcloud's store of previews, without being
 * decoded in PHP. Nextcloud's own Imaginary answers in the same way (OC\StreamImage).
 */
class EngineImage implements IStreamImage {
	public function __construct(
		private EngineAnswer $answer,
	) {
	}

	public function valid(): bool {
		return is_resource($this->answer->stream);
	}

	public function mimeType(): ?string {
		return $this->answer->type;
	}

	public function dataMimeType(): ?string {
		return $this->answer->type;
	}

	public function width(): int {
		return $this->answer->width;
	}

	public function height(): int {
		return $this->answer->height;
	}

	public function resource() {
		return $this->answer->stream;
	}

	public function data(): ?string {
		rewind($this->answer->stream);
		return stream_get_contents($this->answer->stream) ?: null;
	}

	public function widthTopLeft(): int {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function heightTopLeft(): int {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function show(?string $mimeType = null): bool {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function save(?string $filePath = null, ?string $mimeType = null): bool {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function getOrientation(): int {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function fixOrientation(): bool {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function resize(int $maxSize): bool {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function preciseResize(int $width, int $height): bool {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function centerCrop(int $size = 0): bool {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function crop(int $x, int $y, int $w, int $h): bool {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function fitIn(int $maxWidth, int $maxHeight): bool {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function scaleDownToFit(int $maxWidth, int $maxHeight): bool {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function copy(): IImage {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function cropCopy(int $x, int $y, int $w, int $h): IImage {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function preciseResizeCopy(int $width, int $height): IImage {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function resizeCopy(int $maxSize): IImage {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function loadFromData(string $str): GdImage|false {
		throw new \BadMethodCallException(__METHOD__);
	}

	public function readExif(string $data): void {
		throw new \BadMethodCallException(__METHOD__);
	}
}
