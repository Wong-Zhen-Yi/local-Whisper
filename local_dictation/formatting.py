import re


def dictionary_entries(source):
    for line in source.splitlines():
        heard, separator, replacement = line.partition("=>")
        heard = heard.strip()
        correct = replacement.strip() if separator else heard
        if heard and correct:
            yield heard, correct


def format_transcript(text, settings):
    """Format one transcript. Blank lines between long-form chunks are kept."""
    blocks = [_format_block(block, settings) for block in re.split(r"\n\s*\n", text.strip())]
    return "\n\n".join(block for block in blocks if block)


def _format_block(text, settings):
    text = " ".join(text.split())
    if settings.spoken_breaks:
        for phrase, breaks in (("new paragraph", "\n\n"), ("new line", "\n")):
            text = re.sub(rf"[ \t]*\b{phrase}\b[,.!?]?[ \t]*", breaks, text, flags=re.IGNORECASE)

    if settings.clean_fillers:
        text = re.sub(r",[ \t]+(?:um+|uh+)[ \t]*,", "", text, flags=re.IGNORECASE)
        text = re.sub(r"\b(?:um+|uh+)\b(?:[,.!?]+)?[ \t]*", "", text, flags=re.IGNORECASE)
        text = re.sub(r"[ \t]+([,.!?])", r"\1", text)

    text = "\n".join(line.strip() for line in text.split("\n")).strip()
    if settings.clean_fillers or settings.spoken_breaks:
        text = re.sub(r"(^|\n)([a-z])", lambda match: match[1] + match[2].upper(), text)

    entries = {heard.casefold(): correct for heard, correct in dictionary_entries(settings.vocabulary)}
    if entries:
        phrases = "|".join(re.escape(phrase) for phrase in sorted(entries, key=len, reverse=True))
        text = re.sub(rf"(?<!\w)(?:{phrases})(?!\w)", lambda match: entries.get(match[0].casefold(), match[0]),
                      text, flags=re.IGNORECASE)
    return text
