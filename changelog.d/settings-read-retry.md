- Read a settings file once more when Windows refuses the first read at the
  moment another running client replaces the file. Before, the refusal was
  taken for a missing or unreadable file, so a character could start from
  defaults and later save them over its own settings.
