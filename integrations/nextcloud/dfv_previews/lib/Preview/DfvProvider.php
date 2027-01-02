<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Preview;

use OCA\DfvPreviews\AppInfo\Application;
use OCA\DfvPreviews\Service\EngineClient;
use OCA\DfvPreviews\Service\EngineException;
use OCA\DfvPreviews\Service\Failures;
use OCA\DfvPreviews\Service\Formats;
use OCP\Files\File;
use OCP\Files\FileInfo;
use OCP\IAppConfig;
use OCP\IConfig;
use OCP\IImage;
use OCP\Preview\IProviderV2;
use Psr\Log\LoggerInterface;

class DfvProvider implements IProviderV2 {
	/** Nextcloud's own pictures may be of these types only. */
	private const TYPES = ['image/jpeg', 'image/png', 'image/webp'];

	public function __construct(
		private EngineClient $engine,
		private Formats $formats,
		private Failures $failures,
		private IConfig $system,
		private IAppConfig $config,
		private LoggerInterface $logger,
	) {
	}

	public function getMimeType(): string {
		return $this->formats->pattern();
	}

	/** Asked for every file of a folder, so the failures aren't looked up here. */
	public function isAvailable(FileInfo $file): bool {
		return $this->engine->url() !== '' && $file->getSize() > 0 && $file->getSize() <= $this->formats->largest();
	}

	/** Null: Nextcloud tries the next provider. */
	public function getThumbnail(File $file, int $maxX, int $maxY): ?IImage {
		$engine = $this->formats->kept()['engine'] ?? '';
		if ($this->failures->has($file, $engine)) {
			return null;
		}
		$webp = $this->system->getSystemValueString('preview_format', 'jpeg') === 'webp';
		try {
			$answer = $this->engine->send('/v1/thumbnail', $file, [
				'width' => min(max($maxX, 1), 32768),
				'height' => min(max($maxY, 1), 32768),
				'fit' => 'inside',
				'format' => $webp ? 'webp' : 'auto',
				'quality' => min(max($this->config->getValueInt('preview', $webp ? 'webp_quality' : 'jpeg_quality', 80), 1), 100),
			], 120);
			if (!in_array($answer->type, self::TYPES, true) || $answer->width < 1 || $answer->height < 1) {
				throw new EngineException('it answered with something else than a picture');
			}
			return new EngineImage($answer);
		} catch (EngineException $e) {
			$this->failures->remember($file, $engine, $e);
			$this->logger->info('dfv-server gave no preview of file {id}: {why}', ['app' => Application::APP_ID, 'id' => $file->getId(), 'why' => $e->getMessage()]);
			return null;
		}
	}
}
