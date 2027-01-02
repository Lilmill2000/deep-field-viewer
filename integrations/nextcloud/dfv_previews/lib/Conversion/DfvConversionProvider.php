<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Conversion;

use OCA\DfvPreviews\Service\EngineClient;
use OCA\DfvPreviews\Service\EngineException;
use OCA\DfvPreviews\Service\Formats;
use OCP\Files\Conversion\ConversionMimeProvider;
use OCP\Files\Conversion\IConversionProvider;
use OCP\Files\File;
use OCP\Files\GenericFileException;
use OCP\IL10N;

/** "Save as" in the Files app. */
class DfvConversionProvider implements IConversionProvider {
	/** dfv-server's name of the format => type, ending, name to read */
	private const TO = [
		'jpeg' => ['image/jpeg', 'jpg', 'JPEG (.jpg)'],
		'png' => ['image/png', 'png', 'PNG (.png)'],
		'webp' => ['image/webp', 'webp', 'WebP (.webp)'],
		'avif' => ['image/avif', 'avif', 'AVIF (.avif)'],
		'tiff' => ['image/tiff', 'tiff', 'TIFF (.tiff)'],
	];

	public function __construct(
		private EngineClient $engine,
		private Formats $formats,
		private IL10N $l,
	) {
	}

	public function getSupportedMimeTypes(): array {
		$kept = $this->formats->kept();
		$all = [];
		foreach ($kept['convert'] ?? [] as $from) {
			foreach (self::TO as $format => [$type, $extension, $name]) {
				if ($from !== $type && in_array($format, $kept['targets'], true)) {
					$all[] = new ConversionMimeProvider($from, $type, $extension, $this->l->t($name));
				}
			}
		}
		return $all;
	}

	public function convertFile(File $file, string $targetMimeType): mixed {
		if ($file->getSize() > $this->formats->largest()) {
			throw new GenericFileException($this->l->t('The picture is larger than what dfv-server is sent.'));
		}
		$formats = array_combine(array_column(self::TO, 0), array_keys(self::TO));
		try {
			// The server itself may take 50 seconds in the queue and 300 at work.
			return $this->engine->send('/v1/convert', $file, ['format' => $formats[$targetMimeType]], 380)->stream;
		} catch (EngineException $e) {
			throw new GenericFileException($this->l->t('dfv-server could not convert the picture: %s', [$e->getMessage()]));
		}
	}
}
