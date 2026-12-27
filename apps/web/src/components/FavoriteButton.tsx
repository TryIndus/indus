import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Star } from 'lucide-react'
import { useAppContext } from '../app-context'
import { favoritePageSchema, favoriteRequest, favoriteSchema } from '../lib/api'
import { z } from 'zod'

export function FavoriteButton({ symbol }: { symbol: string }) {
  const { api } = useAppContext()
  const cache = useQueryClient()
  const favorites = useQuery({ queryKey: ['favorites'], queryFn: ({ signal }) => api.get('/v1/favorites?page_size=100', favoritePageSchema, signal), retry: 1 })
  const saved = favorites.data?.items.find(item => item.symbol === symbol)
  const toggle = useMutation({
    mutationFn: async () => {
      if (saved) await api.mutate(`/v1/favorites/${saved.id}`, 'DELETE', undefined, z.undefined(), crypto.randomUUID())
      else await api.mutate('/v1/favorites', 'POST', favoriteRequest({ symbol, instrumentType: symbol.includes('/') ? 'crypto' : 'equity' }), favoriteSchema, crypto.randomUUID())
    },
    onSettled: () => cache.invalidateQueries({ queryKey: ['favorites'] }),
  })
  return <>
    <button type="button" aria-pressed={saved !== undefined} disabled={!favorites.data || toggle.isPending} onClick={() => toggle.mutate()} className="ui-button ui-button-outline disabled:opacity-60"><Star size={16} className={saved ? 'fill-primary text-primary' : ''} />{saved ? 'Favorited' : 'Favorite'}</button>
    {toggle.isError && <span role="alert" className="text-sm text-rose-300">Favorites could not be updated.</span>}
  </>
}
