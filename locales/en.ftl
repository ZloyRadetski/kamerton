# Kamerton — English localization (Fluent)

# Navigation
nav-home = Home
nav-search = Search
nav-library = Library
nav-settings = Settings
nav-queue = Queue
nav-devices = Devices
nav-back = Back
nav-pinned = Pinned
nav-playlists = Playlists

# Search & Library
search-placeholder = Track, album, or artist
search-clear = Clear search
search-filter-all = All
search-filter-tracks = Tracks
search-filter-artists = Artists
search-recent = Recent searches
search-recent-clear = Clear
search-more-to-hear = Listen again
search-empty-hint = Search for a track, album, or artist.
search-searching = Searching…
search-albums-playlists = Albums & playlists
search-nothing-title = Nothing found
search-nothing-hint = Check the spelling or try just the artist name.

library-tab-playlists = Playlists
library-tab-albums = Albums
library-tab-artists = Artists
library-tab-tracks = Tracks
library-all = All
library-empty-title = Nothing here yet
library-empty-hint = Items you save in the service will appear here.
library-liked-title = Liked Songs
library-liked-subtitle = Playlist
library-find-placeholder = Find in library
library-nothing-hint = Try another name.

# Lists, Sorting, Cards
list-find-label = Find in list
list-find-placeholder = Find in list
list-searching-part = Searching { $loaded } of { $total }
list-sort-order = Default
list-sort-title = Title
list-sort-artist = Artist
list-sort-album = Album
list-sort-added = Added
list-sort-duration = Time
list-sort-recent = Recent
list-sort-author = Creator
list-nothing-hint = Try another word from the title or artist name.
list-loading-more = Loading more…
list-popular = Popular
list-artist = Artist
list-cut-title = Partially loaded
list-cut-hint = Reopen the list to load the rest.
list-hidden-title = Hidden: { $count }
list-hidden-hint = These are podcasts, local files, or tracks currently unavailable in the service.
list-private-title = Tracks unavailable
list-private-hint = The service does not expose this playlist's tracks to apps.
list-empty = Nothing here yet.
home-empty-hint = Try finding something in Search.

# Actions & Menus
action-play = Play
action-listen = Play
action-listen-card = Play { $title }
action-pause = Pause
action-shuffle-play = Shuffle play
action-pin = Pin
action-unpin = Unpin
action-move-up = Move up
action-move-down = Move down
action-remove-queue = Remove from queue
action-track-actions = Track actions
action-clear = Clear
action-show-all = Show all
action-close = Close
action-like = Add to liked
action-unlike = Remove from liked
action-play-next = Play next
action-enqueue = Add to queue
action-to-playlist = Add to playlist
action-to-album = Go to album
action-to-artist = Go to artist
action-open-in = Open in { $service }
menu-loading-playlists = Loading playlists…
menu-find-playlist = Find playlist
menu-no-playlists = Nothing found.

# Queue
queue-empty-title = Queue is empty
queue-empty-hint = Play something to see what is up next.
queue-now = Now playing
queue-next = Up next
queue-next-empty = Nothing up next. Add tracks from Search or Library.

# Player
player-now-playing = Now playing
player-no-lyrics = No lyrics for this track.
player-collapse-lyrics = Collapse lyrics
player-expand-lyrics = Expand lyrics
player-collapse = Collapse player
player-expand = Expand player
player-open-track = Open player: { $title }
player-add-liked = Add to liked
player-remove-liked = Remove from liked
player-seek = Seek
player-shuffle = Shuffle
player-previous = Previous track
player-next = Next track
player-repeat-off = Repeat off
player-repeat-all = Repeat queue
player-repeat-one = Repeat track
player-volume = Volume

# Devices
devices-this-phone = This phone
devices-this-pc = This computer
devices-playing-here = Music is playing here.
devices-state-playing = Playing: { $title }
devices-state-paused = Paused: { $title }
devices-state-idle = Nothing playing

# Settings
settings-source = Music source
settings-connect = Connect { $service }
settings-source-note = One service plays at a time. Each keeps its own queue.
settings-player = Player
settings-tint-title = Accent from cover
settings-tint-info = Buttons and seek bar adapt to the playing track
settings-words-title = Lyrics
settings-words-info = When unavailable from the service, fetch from lrclib.net
settings-netease-title = Search lyrics on NetEase
settings-netease-info = When lrclib.net has no synced lyrics. Only title and artist are sent
settings-language-title = Language
settings-language-auto = System default
settings-language-ru = Русский
settings-language-en = English
settings-close-title = When closing window
settings-close-ask = Ask
settings-close-tray = Minimize to tray
settings-close-quit = Quit
settings-accounts = Accounts
settings-logout = Sign out
settings-logout-confirm = Sign out?
settings-logout-label = Sign out of { $service }
settings-last-playing = Playing: { $title }, { $time }
settings-last-paused = Paused: { $title }, { $time }

# Welcome & Login
welcome-title = Where should we play from?
welcome-body = You can connect a second service later in Settings.
login-step = { $service }, step { $number } of { $total }
login-code = Code
login-clipboard-empty = Clipboard is empty
login-pasted-chars = Characters pasted: { $count }
login-paste = Paste
login-waiting = Waiting for connection
login-checking = Checking…
loading = Loading

# Toasts
toast-liked = Added to Liked
toast-unliked = Removed from Liked
toast-play-next = Playing next
toast-enqueued = Added to queue
toast-added-playlist = Added to "{ $title }"

# Errors
error-auth-title = Sign in required
error-auth-text = The service signed you out. Sign in again to continue.
error-premium-title = Premium required
error-premium-text = This service only plays with a paid subscription.
error-unavailable-title = Unavailable
error-unavailable-text = This track or list is currently unavailable.
error-rate-limited-title = Too many requests
error-rate-limited-text = The service asks us to wait a bit.
error-rate-limited-wait = The service asks us to wait { $seconds } s.
error-offline-title = Offline
error-offline-text = Your queue and position are saved. Playback will resume when back online.
error-outdated-title = Update required
error-outdated-text = This player version no longer plays. Please download a newer one.
error-service-changed-title = Service changed
error-service-changed-text = Something changed on the service side. Check for a Kamerton update.
error-unsupported-title = Not supported here
error-unsupported-text = This service does not support this action.
error-invalid-title = Check your input
error-invalid-text = That value did not work. Check it and try again.
error-other-title = Something went wrong
error-other-text = Please try again.
fix-retry = Retry
fix-login = Sign in
fix-update = Update
fix-settings = Open Settings
fix-back = Back

# Plurals & Dates
count-tracks = { $n ->
    [one] { $n } track
    *[other] { $n } tracks
}
count-albums = { $n ->
    [one] { $n } album
    *[other] { $n } albums
}
date-today = today
date-yesterday = yesterday
date-days-ago = { $n ->
    [one] { $n } day ago
    *[other] { $n } days ago
}

# Tray & Close dialog
tray-open = Open Kamerton
tray-hide = Hide window
tray-minimize = Minimize to tray
tray-quit = Quit
tray-playing = Playing
tray-paused = Paused
tray-next-up = Up next
tray-playback = Playback
tray-volume = Volume
tray-mute = Mute
tray-unmute = Unmute
tray-liked = Liked
tray-repeat = Repeat
track-recommended = Recommended
close-dialog-title = Close Kamerton?
close-dialog-text = You can minimize to the system tray so music keeps playing in the background.
close-dialog-tray = Minimize to tray
close-dialog-quit = Quit
close-dialog-cancel = Cancel
close-dialog-remember = Remember choice

# Radio, Autoplay & Blocklist (Stage 5)
action-radio = Track radio
action-block-track = Don't play this track
action-unblock-track = Unblock track
action-block-artist = Don't play this artist
action-unblock-artist = Unblock artist
action-undo = Undo
queue-autoplay = Autoplay
queue-autoplay-info = Add similar tracks when the queue ends
toast-track-blocked = Track hidden from playback
toast-artist-blocked = Artist hidden from playback
toast-unblocked = Unblocked
toast-all-blocked = All tracks in this list are blocked
toast-radio-started = Radio started
toast-radio-empty = Could not find similar tracks
settings-blocklist = Blocklist
settings-blocklist-featured-title = Block featured appearances
settings-blocklist-featured-info = Skip tracks where a blocked artist is featured
settings-blocklist-empty = Blocklist is empty.
settings-blocklist-unblock = Unblock

# Recommendations (Stage 5)
action-radio-start = Start radio
action-related = Related
queue-autoplay-section = Similar tracks next
home-explore = Explore
home-period-short = Last month
home-period-medium = Last 6 months
home-period-long = All time
related-title = Related to "{ $title }"
related-empty = No related recommendations found yet.
shelf-mix = Mix from your music
shelf-new-releases = New from your artists
shelf-recent = Recently played
shelf-top-artists = Most played
shelf-playlists = Your playlists
shelf-saved-albums = Saved albums
shelf-albums-singles = Albums & singles
shelf-collaborators = Featured with
shelf-similar-tracks = Similar tracks
shelf-related-playlists = Related playlists

