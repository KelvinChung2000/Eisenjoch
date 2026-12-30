module IBUF (output O, input I);
	PAD pad (.PAD(I));
	(* BEL_TYPES = "IOB33_INBUF_EN IOB18_INBUF_DCIEN" *) INBUF _TECHMAP_REPLACE_ (.OUT(O), .PAD(I));
endmodule

module OBUF (output O, input I);
	PAD pad (.PAD(O));
	(* BEL_TYPES = "IOB33_OUTBUF IOB18_OUTBUF_DCIEN" *) OUTBUF _TECHMAP_REPLACE_ (.OUT(O), .IN(I));
endmodule

/// The other pins of the BEL select I0 where they have no net.
module BUFG (output O, input I);
	BUFGCTRL _TECHMAP_REPLACE_ (.O(O), .I0(I));
endmodule
