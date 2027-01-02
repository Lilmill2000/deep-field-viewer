<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Service;

use OCA\DfvPreviews\AppInfo\Application;
use OCP\Files\File;
use OCP\Http\Client\IClientService;
use OCP\Http\Client\IResponse;
use OCP\IAppConfig;
use OCP\ITempManager;

/** Speaks to dfv-server (its addresses under /v1). */
class EngineClient {
	public function __construct(
		private IClientService $clients,
		private IAppConfig $config,
		private ITempManager $temp,
	) {
	}

	/** The server's address, or '' if none is set or it isn't one. */
	public function url(): string {
		$url = rtrim(trim($this->config->getValueString(Application::APP_ID, 'url')), '/');
		return preg_match('~^https?://[^/?#@\s]+(/[^?#\s]*)?$~i', $url) === 1 ? $url : '';
	}

	/**
	 * @return array<string, mixed> what the server says, from JSON
	 * @throws EngineException
	 */
	public function get(string $path): array {
		$answer = $this->request('get', $path, ['timeout' => 10]);
		$body = (string)$answer->getBody();
		$this->mustBeGood($answer, $body);
		$told = json_decode($body, true);
		if (!is_array($told)) {
			throw new EngineException('what answers there is not a dfv-server');
		}
		return $told;
	}

	/**
	 * Sends a file and takes the picture that comes back.
	 *
	 * @param array<string, string|int> $options
	 * @throws EngineException
	 */
	public function send(string $path, File $file, array $options, int $seconds): EngineAnswer {
		// Only the extension is told: some kinds can't be known from their content.
		$extension = strtolower(pathinfo($file->getName(), PATHINFO_EXTENSION));
		if (preg_match('/^[a-z0-9]{1,8}$/', $extension) === 1) {
			$options['name'] = 'picture.' . $extension;
		}
		$to = $this->temp->getTemporaryFile();
		if ($to === false) {
			throw new EngineException('there is no place for a temporary file', 503);
		}
		$in = $file->fopen('r');
		if (!is_resource($in)) {
			throw new EngineException('the file could not be read', 503); // as "busy": it may go the next time
		}
		try {
			// Not 'stream': with it Guzzle leaves curl for PHP's own streams, and those take the whole file into memory first.
			$answer = $this->request('post', $path, [
				'query' => $options,
				'headers' => [
					'Content-Type' => $file->getMimeType(),
					// Said here, as Guzzle would take it from the file on the disk, which is longer if it is encrypted.
					'Content-Length' => (string)$file->getSize(),
				],
				'body' => $in,
				'sink' => $to,
				'timeout' => $seconds,
			]);
			$this->mustBeGood($answer, (string)file_get_contents($to, length: 4096));
			$stream = fopen($to, 'r');
			if ($stream === false) {
				throw new EngineException('the answer could not be read');
			}
			return new EngineAnswer($stream, $answer->getHeader('Content-Type'),
				(int)$answer->getHeader('Image-Width'), (int)$answer->getHeader('Image-Height'));
		} finally {
			if (is_resource($in)) {
				fclose($in);
			}
			@unlink($to); // what is open stays readable
		}
	}

	/** @param array<string, mixed> $options */
	private function request(string $method, string $path, array $options): IResponse {
		$url = $this->url();
		if ($url === '') {
			throw new EngineException('no address is set');
		}
		$token = $this->config->getValueString(Application::APP_ID, 'token');
		if ($token !== '') {
			$options['headers']['Authorization'] = 'Bearer ' . $token;
		}
		$start = microtime(true);
		try {
			return $this->clients->newClient()->$method($url . $path, $options + [
				'connect_timeout' => 3,
				'http_errors' => false,
				'allow_redirects' => false,
				'version' => '1.1',
				'nextcloud' => ['allow_local_address' => true],
			]);
		} catch (\Throwable $e) {
			// The first exception isn't passed on: its trace has the token in it, and would end up in the log.
			$late = microtime(true) - $start >= $options['timeout'] - 1;
			$why = preg_replace('~ \(see https?://.*~s', '', $e->getMessage());
			throw new EngineException($late ? 'it took too long' : 'no answer: ' . $why, $late ? 504 : 0);
		}
	}

	private function mustBeGood(IResponse $answer, string $body): void {
		$status = $answer->getStatusCode();
		if ($status === 200) {
			return;
		}
		$message = json_decode($body, true)['error']['message'] ?? null;
		throw new EngineException(is_string($message) ? mb_substr($message, 0, 500) : 'it answered with status ' . $status, $status);
	}
}
