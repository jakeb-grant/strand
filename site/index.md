<section class="intro">

# Strand

<p class="lede">A toolkit for Wayland shells. Write bars, launchers, lock screens and panels in one small typed language; save the file and the running shell follows.</p>

<p class="actions"><a class="btn primary" href="start/install.html">Install</a><a class="btn" href="guide/index.html">Read the guide</a><a class="btn" href="start/why.html">Why Strand</a></p>

</section>

<section class="hello">

```example hello
```

</section>

<section class="watch">
<div class="film"><video src="assets/film.mp4" poster="assets/film.jpg" width="1920" height="1080" controls playsinline preload="none" aria-label="Strand in 72 seconds, with music. A bar is typed as eight lines of code and appears when the file is saved. A whole desktop is then built part by part while its one file, 413 lines, scrolls past. A colour is changed in the file while the shell runs, and a typing mistake leaves the last good version running. Three more finished shells follow, then Strand on Hyprland, labwc, niri and sway."></video><button type="button" class="film-play" hidden><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M7 4.5v15l12.5-7.5z" fill="currentColor"/></svg>Watch, 1:12</button></div>
</section>

<section class="shells">

## Start from a finished shell

Pick one you like and change it.

<div class="shots four">
<a href="gallery.html#island"><img src="assets/gallery/island-small.jpg" width="960" height="540" loading="lazy" alt="A dark glass launcher over dunes, open on a playing song"><b>Island</b><span>A pill at the top that becomes the launcher, notifications and the lock screen.</span></a>
<a href="gallery.html#desktop"><img src="assets/gallery/desktop-small.jpg" width="960" height="540" loading="lazy" alt="A desktop with a dock and two windows over a bright wallpaper"><b>Desktop</b><span>A bar, a dock and a control centre, coloured by the wallpaper.</span></a>
<a href="gallery.html#rail"><img src="assets/gallery/rail-small.jpg" width="960" height="540" loading="lazy" alt="A dark frame with a drawer of settings open beside two windows"><b>Rail</b><span>A frame round the screen whose drawers open out of one side.</span></a>
<a href="gallery.html#pocket"><img src="assets/gallery/pocket-small.jpg" width="960" height="540" loading="lazy" alt="The time in huge black figures beside a red disc"><b>Pocket</b><span>A printed poster of the time, in one file.</span></a>
</div>

<p><a href="gallery.html">Gallery</a></p>

</section>

<section class="row">
<div class="row-copy">

## Changes move on springs

When a value changes, the sizes, positions and colours it controls animate
to the new one. Spring curves are theme tokens you can retune, and a
single property can use its own, written after `~`.

<p><a href="concepts/motion.html">Motion</a></p>

</div>

```example springs
```

</section>

<section class="row">
<div class="row-copy">

## Save, and the shell follows

Strand watches your config. When you save, what you changed animates to
its new value, and the rest keeps its state, an open popup or the text
typed into a launcher.

Every name, field and type is known before the shell starts. A save with
errors leaves the last good version running, and the check says what is
wrong and where, and usually how to fix it.

<p><a href="concepts/live-reload.html">Live reload</a></p>

</div>

```strand-check
bar Top {
  edge: top; height: 32
  text pct(battery.precent)
}
```

</section>

<section class="docs">

## The documentation

<nav class="index" aria-label="The documentation">
<a href="start/install.html"><b>Start</b><span>Install Strand and run a shell.</span></a>
<a href="guide/index.html"><b>Guide</b><span>Five levels, from one bar to a full shell.</span></a>
<a href="how-to/calendar-popup.html"><b>How-to</b><span>Complete configs for common pieces.</span></a>
<a href="concepts/language.html"><b>Concepts</b><span>The language, state, theming, layout and motion.</span></a>
<a href="tools/editor.html"><b>Tools</b><span>Your editor, the strand command and the inspector.</span></a>
<a href="reference/elements/index.html"><b>Reference</b><span>Every element, service, type and function.</span></a>
</nav>

<p class="note">Strand runs on sway, Hyprland, niri and labwc, and every build is tested on all four.</p>

<p class="note">Using an AI assistant? Every page is also plain Markdown: point it at <a href="llms.txt">llms.txt</a>, or give it <a href="llms-full.txt">the whole docs in one file</a>.</p>

</section>
