<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Service;

use OCP\Files\FileInfo;
use OCP\IDBConnection;

/**
 * Files that the server could make no picture of, so that they aren't sent again at every
 * look into their folder. In the database, as many small servers have no memory cache.
 * The entry with file number 0 is the server itself: "not there".
 */
class Failures {
	private const TABLE = 'dfv_previews_failures';
	private const SERVER = 0;

	public function __construct(
		private IDBConnection $db,
	) {
	}

	/** Should this file be left alone for now? */
	public function has(FileInfo $file, string $engine): bool {
		$query = $this->db->getQueryBuilder();
		$query->select('*')->from(self::TABLE)
			->where($query->expr()->in('file_id', $query->createNamedParameter([self::SERVER, (int)$file->getId()], $query::PARAM_INT_ARRAY)))
			->andWhere($query->expr()->gt('until', $query->createNamedParameter(time(), $query::PARAM_INT)));
		$result = $query->executeQuery();
		$rows = $result->fetchAll();
		$result->closeCursor();
		foreach ($rows as $row) {
			if ((int)$row['file_id'] === self::SERVER || ((int)$row['mtime'] === $file->getMTime() && (string)$row['engine'] === $engine)) {
				return true;
			}
		}
		return false;
	}

	public function remember(FileInfo $file, string $engine, EngineException $why): void {
		$seconds = match ($why->getCode()) {
			413, 415, 422, 501 => 86400, // the file is at fault, and stays so
			408, 500, 504, 507 => 3600, // it may have been the moment
			503 => 0, // busy: the next look may try again
			default => null, // not there, wrong token, not a dfv-server: no file will do better
		};
		if ($seconds === null) {
			$this->put(self::SERVER, 0, '', 30);
		} elseif ($seconds > 0) {
			$this->put((int)$file->getId(), $file->getMTime(), $engine, $seconds);
		}
	}

	public function serverIsBack(): void {
		$query = $this->db->getQueryBuilder();
		$query->delete(self::TABLE)->where($query->expr()->eq('file_id', $query->createNamedParameter(self::SERVER, $query::PARAM_INT)))->executeStatement();
	}

	public function forgetAll(): void {
		$this->db->getQueryBuilder()->delete(self::TABLE)->executeStatement();
	}

	public function forgetOld(): void {
		$query = $this->db->getQueryBuilder();
		$query->delete(self::TABLE)->where($query->expr()->lte('until', $query->createNamedParameter(time(), $query::PARAM_INT)))->executeStatement();
	}

	private function put(int $id, int $mtime, string $engine, int $seconds): void {
		$this->db->setValues(self::TABLE, ['file_id' => $id], ['mtime' => $mtime, 'engine' => mb_substr($engine, 0, 64), 'until' => time() + $seconds]);
	}
}
