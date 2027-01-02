<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Service;

use OCA\DfvPreviews\AppInfo\Application;
use OCP\Files\IMimeTypeDetector;
use OCP\IAppConfig;

/**
 * What the server can do. It is asked once a day by a background job (AskServer);
 * everything else here only reads what was kept in the app's settings.
 *
 * @psalm-type Kept = array{url: string, at: int, version: string, engine: string, sandbox: string, max_body: int, heic: bool,
 *     names: list<string>, always: list<string>, common: list<string>, convert: list<string>, targets: list<string>, teach: array<string, string>}
 */
class Formats {
	/** What Nextcloud shows not at all, or worse. The engine's names. */
	private const ALWAYS = ['raw', 'psd', 'exr', 'fits', 'jpegxl', 'avif', 'jpeg2k', 'dicom', 'rgbe', 'tga', 'heif', 'qoi', 'dds', 'sgi', 'jpegxr'];
	/** What it asks for only if the switch in the settings is on */
	private const COMMON = ['jpeg', 'png', 'gif', 'webp', 'bmp', 'tiff'];
	/** Endings that mostly belong to something else (sports watches, plain data) */
	private const NOT_TAUGHT = ['fit', 'raw', 'rgb', 'bw'];
	/** What the Viewer shows by itself, or as soon as there is a preview for it */
	private const VIEWER_HAS = ['image/heic', 'image/heif', 'image/tiff'];
	/** Only these may be given to a file: a type like text/html from a wrong server would be a hole. */
	private const TYPE = '~^(image/(?!svg)[a-z0-9.+-]{1,60}|application/(x-photoshop|dicom))$~';

	private const DAY = 86400;
	private const HOUR = 3600;

	/** @var Kept|array{}|null */
	private ?array $kept = null;

	public function __construct(
		private EngineClient $engine,
		private IAppConfig $config,
		private IMimeTypeDetector $detector,
		private Failures $failures,
	) {
	}

	/** @return Kept|array{} */
	public function kept(): array {
		return $this->kept ??= $this->config->getValueArray(Application::APP_ID, 'server');
	}

	/** @param Kept $kept */
	private function keep(array $kept): void {
		$this->config->setValueArray(Application::APP_ID, 'server', $kept);
		$this->kept = $kept;
	}

	/** @return list<string> the types that previews are made for; none without a server */
	public function types(): array {
		$kept = $this->kept();
		if ($kept === [] || $this->engine->url() === '') {
			return [];
		}
		return $this->config->getValueBool(Application::APP_ID, 'common') ? [...$kept['always'], ...$kept['common']] : $kept['always'];
	}

	/**
	 * The types as one regular expression. Nextcloud asks the provider with the LONGEST
	 * expression first: Imaginary's has 92 characters, so this one is filled up to 200.
	 * It has to be one for JavaScript too, as the Viewer reads those of all providers.
	 */
	public function pattern(): string {
		$types = array_map(static fn (string $type): string => preg_quote($type, '/'), $this->types());
		return '/^(?:' . str_pad(implode('|', [...$types, 'none']), 200, '-') . ')$/';
	}

	/** @return list<string> */
	public function viewerTypes(): array {
		return array_values(array_diff($this->kept()['always'] ?? [], self::VIEWER_HAS));
	}

	/** The size in bytes that is still sent. */
	public function largest(): int {
		$own = $this->config->getValueInt(Application::APP_ID, 'max_mb', 250) * 1024 * 1024;
		return min($own, $this->kept()['max_body'] ?? $own);
	}

	/** Is it time to ask the server again? */
	public function due(): bool {
		$kept = $this->kept();
		$now = time();
		if ($this->engine->url() === '' || $this->config->getValueInt(Application::APP_ID, 'tried') > $now - self::HOUR) {
			return false;
		}
		return $kept === [] || $kept['url'] !== $this->engine->url() || $kept['at'] < $now - self::DAY;
	}

	/** After a change in the settings: ask at the next chance. */
	public function askSoon(): void {
		$this->config->deleteKey(Application::APP_ID, 'tried');
		$this->failures->serverIsBack();
		$kept = $this->kept();
		if ($kept !== []) {
			$this->keep(['at' => 0] + $kept);
		}
	}

	/**
	 * Asks the server and keeps what it says. Takes up to 20 seconds: never while a page is made.
	 *
	 * @return Kept
	 * @throws EngineException
	 */
	public function refresh(): array {
		$this->config->setValueInt(Application::APP_ID, 'tried', time());
		$before = $this->kept();
		$status = $this->engine->get('/v1/status');
		$list = $this->engine->get('/v1/formats')['kinds'] ?? null;
		if (!is_array($list) || !is_string($status['version'] ?? null)) {
			throw new EngineException('what answers there is not a dfv-server');
		}
		$kept = [
			'url' => $this->engine->url(),
			'at' => time(),
			'version' => $status['version'],
			'engine' => (string)($status['engine'] ?? ''),
			'sandbox' => (string)($status['sandbox'] ?? ''),
			'max_body' => (int)($status['max_body'] ?? 0) ?: PHP_INT_MAX,
		] + $this->sort($list);
		$this->keep($kept);
		$this->config->deleteKey(Application::APP_ID, 'tried');
		if ($kept['url'] === ($before['url'] ?? '') && $kept['engine'] === $before['engine']) {
			$this->failures->serverIsBack();
		} else {
			$this->failures->forgetAll();
		}
		return $kept;
	}

	/**
	 * The list of /v1/formats, by what it is needed for.
	 *
	 * @param array<mixed> $list
	 */
	private function sort(array $list): array {
		// What Nextcloud itself calls these files, without what we taught it
		$theirs = array_diff_key(array_map(static fn (array $types): string => $types[0], $this->detector->getAllMappings()), $this->kept()['teach'] ?? []);
		$sorted = ['heic' => false, 'names' => [], 'always' => [], 'common' => [], 'convert' => [], 'targets' => [], 'teach' => []];
		foreach ($list as $kind) {
			if (!is_array($kind) || !is_array($kind['extensions'] ?? null) || !is_string($kind['mime'] ?? null)) {
				continue;
			}
			foreach ((array)($kind['saves'] ?? []) as $format) {
				if (($format['written'] ?? false) === true) {
					$sorted['targets'][] = (string)($format['format'] ?? '');
				}
			}
			$name = $kind['kind'] ?? '';
			$group = in_array($name, self::ALWAYS, true) ? 'always' : 'common';
			if (($kind['opens'] ?? false) !== true || ($group === 'common' && !in_array($name, self::COMMON, true))) {
				continue;
			}
			$types = $new = [];
			foreach ($kind['extensions'] as $extension) {
				$extension = ltrim(strtolower((string)$extension), '.');
				if (isset($theirs[$extension])) {
					$types[] = $theirs[$extension];
				} elseif ($group === 'always' && preg_match('/^[a-z0-9]{1,8}$/', $extension) === 1 && !in_array($extension, self::NOT_TAUGHT, true)) {
					$new[] = $extension;
				}
			}
			$good = static fn (array $some): array => array_values(array_unique(preg_grep(self::TYPE, array_filter($some, is_string(...)))));
			$named = $good($types) ?: $good([$kind['mime']]);
			if ($named === []) {
				continue;
			}
			$sorted['heic'] = $sorted['heic'] || $name === 'heif';
			$sorted['names'][] = (string)($kind['name'] ?? $name);
			$sorted['convert'] = [...$sorted['convert'], ...$named];
			$sorted[$group] = [...$sorted[$group], ...$good([...$named, $kind['mime'], ...(array)($kind['more_mimes'] ?? [])])];
			// A new ending gets the type that the kind's other files already have: .cr3 is what .cr2 is.
			$sorted['teach'] += array_fill_keys($new, $named[0]);
		}
		foreach (['always', 'common', 'convert', 'targets'] as $each) {
			$sorted[$each] = array_values(array_unique($sorted[$each]));
		}
		return $sorted;
	}
}
