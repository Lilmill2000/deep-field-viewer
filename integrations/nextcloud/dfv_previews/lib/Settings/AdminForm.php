<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Settings;

use OCA\DfvPreviews\AppInfo\Application;
use OCA\DfvPreviews\Service\EngineClient;
use OCA\DfvPreviews\Service\Formats;
use OCP\IAppConfig;
use OCP\IDateTimeFormatter;
use OCP\IL10N;
use OCP\IUser;
use OCP\Settings\DeclarativeSettingsTypes as Types;
use OCP\Settings\IDeclarativeSettingsFormWithHandlers;

class AdminForm implements IDeclarativeSettingsFormWithHandlers {
	/** What Nextcloud's settings page shows and sends back in place of a secret */
	private const SECRET = 'dummySecret';

	public function __construct(
		private IAppConfig $config,
		private EngineClient $engine,
		private Formats $formats,
		private IDateTimeFormatter $dates,
		private IL10N $l,
	) {
	}

	public function getSchema(): array {
		return [
			// Without the app's name in front: the settings page takes it off before it sends a value.
			'id' => 'server',
			'priority' => 10,
			'section_type' => Types::SECTION_TYPE_ADMIN,
			'section_id' => Application::APP_ID,
			'storage_type' => Types::STORAGE_TYPE_EXTERNAL,
			'title' => 'dfv-server',
			'description' => $this->l->t('Pictures that Nextcloud can\'t show by itself are sent to your own dfv-server, which makes the previews.') . ' ' . $this->state(),
			'doc_url' => '',
			'fields' => [
				[
					'id' => 'url', 'type' => Types::URL, 'title' => $this->l->t('Address'), 'default' => '',
					'placeholder' => 'http://dfv-server:8790', 'description' => $this->l->t('As this Nextcloud reaches it. Empty: nothing is sent.'),
				],
				[
					'id' => 'token', 'type' => Types::PASSWORD, 'title' => $this->l->t('Token'), 'default' => '', 'sensitive' => true,
					'placeholder' => '', 'description' => $this->l->t('The one that dfv-server was started with.'),
				],
				[
					'id' => 'common', 'type' => Types::CHECKBOX, 'title' => $this->l->t('Also JPEG, PNG, GIF, WebP, BMP and TIFF'), 'default' => false,
					'description' => $this->l->t('Otherwise these stay with Nextcloud or Imaginary.'),
				],
				[
					'id' => 'max_mb', 'type' => Types::NUMBER, 'title' => $this->l->t('Largest file, in MB'), 'default' => 250,
					'placeholder' => '250', 'description' => $this->l->t('Larger files get no preview here. dfv-server has a limit of its own.'),
				],
			],
		];
	}

	public function getValue(string $fieldId, IUser $user): mixed {
		return match ($fieldId) {
			'url' => $this->config->getValueString(Application::APP_ID, 'url'),
			'token' => $this->config->getValueString(Application::APP_ID, 'token') === '' ? '' : self::SECRET,
			'common' => $this->config->getValueBool(Application::APP_ID, 'common'),
			'max_mb' => $this->config->getValueInt(Application::APP_ID, 'max_mb', 250),
		};
	}

	/** The page saves while one is still typing, so the server isn't asked here: a half-typed address must not get the token. */
	public function setValue(string $fieldId, mixed $value, IUser $user): void {
		switch ($fieldId) {
			case 'url':
				$this->config->setValueString(Application::APP_ID, 'url', trim((string)$value));
				$this->formats->askSoon();
				break;
			case 'token':
				if ($value !== self::SECRET) {
					$this->config->setValueString(Application::APP_ID, 'token', trim((string)$value), sensitive: true);
					$this->formats->askSoon();
				}
				break;
			case 'common':
				$this->config->setValueBool(Application::APP_ID, 'common', (bool)$value);
				break;
			case 'max_mb':
				$this->config->setValueInt(Application::APP_ID, 'max_mb', min(max((int)$value, 1), 100000));
				break;
		}
	}

	private function state(): string {
		if ($this->engine->url() === '') {
			return $this->config->getValueString(Application::APP_ID, 'url') === ''
				? $this->l->t('There is no address yet, so nothing is sent.')
				: $this->l->t('The address below isn\'t one: it has to look like http://dfv-server:8790.');
		}
		$kept = $this->formats->kept();
		if ($kept === [] || $kept['url'] !== $this->engine->url() || $kept['at'] === 0) {
			return $this->l->t('The server hasn\'t been asked yet what it opens. That happens with the next background job, or at once when you open the overview of the administration settings.');
		}
		$state = $this->l->t('dfv-server %1$s was last asked on %2$s. It opens: %3$s.', [$kept['version'], $this->dates->formatDateTime($kept['at']), implode(', ', $kept['names'])]);
		if (!$kept['heic']) {
			$state .= ' ' . $this->l->t('It can\'t open HEIC, the format of iPhone photos. Those stay with what shows them now: if you switch Imaginary off, they have no previews.');
		}
		return $state;
	}
}
