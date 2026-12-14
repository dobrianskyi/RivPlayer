Source: https://github.com/ropoctl/oxideav-vaapi.git at 349446c858e66707c44749af9da8197bd6a5e59f (MIT).
RivPlayer needs the decoder allocator to skip exported surfaces still in use by
the renderer. Local changes: Display::reserve_presentation, DecodeSession::lease
and acquire, and larger AV1/VP9 reference-count arrays. Revisit vendoring once
the upstream bridge provides presentation leases.
